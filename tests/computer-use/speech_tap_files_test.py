#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Where the screen-reader speech taps keep their capture (#518).

Everything the screen reader says ends up in the tap's capture log and on its
socket, so the taps must keep both in a directory only the capturing user can
enter -- never in the shared /tmp, where every account could read the log,
plant a symbolic link at its name, or pre-create the configuration the macOS
provider reads its socket path from.

Three groups of tests, all of which run on Linux:

* ``LinuxModuleCaptureTest`` drives the speech-dispatcher output module
  (fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py) through its
  path functions;
* ``ProviderTapFilesTest`` builds the macOS provider's file rules
  (fixtures/computer-use/speech-provider/ah_speech_tap_files.c, plain POSIX C
  for exactly this reason) as a shared library and drives it through ctypes;
* ``ProviderSourceTest`` reads the provider's Objective-C source and its
  entitlements: no ``%{public}`` in any ``os_log`` format, and no sandbox
  exception for the shared /tmp.

The functions under test take the uid whose files they may use as a
parameter, so "another account's directory" is simulated without root: a
directory of ours is another account's as far as ``uid + 1`` is concerned.

Each test was verified non-vacuous by putting the defect back and watching
it fail; the mutations are named in the test docstrings ("Mutation: ...").

Run: ``python3 tests/computer-use/speech_tap_files_test.py``. The full
unittest output goes to a log file whose path is printed; a run prints only
its summary on success.
"""

import contextlib
import ctypes
import importlib.util
import os
import pathlib
import plistlib
import re
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]
FIXTURES = REPO / "fixtures" / "computer-use"
MODULE_PATH = FIXTURES / "speech-dispatcher" / "ah-agent-harbor.py"
PROVIDER_DIR = FIXTURES / "speech-provider"
TAP_FILES_C = PROVIDER_DIR / "ah_speech_tap_files.c"
TAP_FILES_H = PROVIDER_DIR / "ah_speech_tap_files.h"
PROVIDER_M = PROVIDER_DIR / "ah_speech_provider.m"
ENTITLEMENTS = PROVIDER_DIR / "Extension.entitlements"


def load_module():
    """Import the hyphen-named module file under a private name."""
    spec = importlib.util.spec_from_file_location("ah_agent_harbor_under_test", MODULE_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def mode_of(path):
    return stat.S_IMODE(os.lstat(path).st_mode)


@contextlib.contextmanager
def umask(value):
    previous = os.umask(value)
    try:
        yield
    finally:
        os.umask(previous)


class TempDirTestCase(unittest.TestCase):
    """A fresh 0700 scratch directory per test, removed afterwards."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="ah-speech-tap-test-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.euid = os.geteuid()
        self.other_uid = self.euid + 1

    def make_dir(self, name, mode=0o700):
        path = os.path.join(self.tmp, name)
        os.mkdir(path)
        os.chmod(path, mode)
        return path

    def write_file(self, path, data=b"", mode=0o600):
        with open(path, "wb") as handle:
            handle.write(data)
        os.chmod(path, mode)
        return path

    def read_file(self, path):
        with open(path, "rb") as handle:
            return handle.read()


# ---------------------------------------------------------------------------
# The Linux speech-dispatcher module
# ---------------------------------------------------------------------------


class LinuxModuleCaptureTest(TempDirTestCase):
    @classmethod
    def setUpClass(cls):
        cls.mod = load_module()

    def runtime_env(self):
        runtime_dir = self.make_dir("run")
        return runtime_dir, {"XDG_RUNTIME_DIR": runtime_dir}

    def resolved(self, env):
        """The default capture paths for `env`, checked to lie in this test's scratch dir.

        Checked before anything is written, so that a test never creates,
        writes or tightens anything in the real /tmp, even when the code under
        test (or a mutation of it) sends the default there.
        """
        paths = self.mod.resolve_capture_paths(env, self.euid)
        self.assertTrue(paths.directory.startswith(self.tmp + os.sep), paths.directory)
        return paths

    def test_default_capture_is_in_the_private_runtime_dir(self):
        """The default socket and log sit in `$XDG_RUNTIME_DIR/ah-speech/`.

        Mutation: the base's `/tmp/ah-speech-dispatcher.sock` default.
        """
        runtime_dir, env = self.runtime_env()
        paths = self.resolved(env)
        directory = os.path.join(runtime_dir, "ah-speech")
        self.assertEqual(paths.socket, os.path.join(directory, "ah-speech-dispatcher.sock"))
        self.assertEqual(paths.log, paths.socket + ".log")
        self.assertEqual(paths.directory, directory)
        self.assertTrue(paths.owns_directory)

    def test_default_capture_is_never_in_the_shared_tmp(self):
        """Without a usable runtime dir the default is per user, never `/tmp` itself.

        A runtime dir that is missing, relative, a symbolic link, open to
        other accounts or another account's is not used.

        Mutation: the base's `/tmp/ah-speech-dispatcher.sock` default.
        """
        good = self.make_dir("good")
        linked = os.path.join(self.tmp, "linked")
        os.symlink(good, linked)
        cases = {
            "unset": ({}, self.euid),
            "empty": ({"XDG_RUNTIME_DIR": ""}, self.euid),
            "relative": ({"XDG_RUNTIME_DIR": "run/user"}, self.euid),
            "missing": ({"XDG_RUNTIME_DIR": os.path.join(self.tmp, "absent")}, self.euid),
            "symlink": ({"XDG_RUNTIME_DIR": linked}, self.euid),
            "world-writable": ({"XDG_RUNTIME_DIR": self.make_dir("open", 0o1777)}, self.euid),
            "group-writable": ({"XDG_RUNTIME_DIR": self.make_dir("group", 0o770)}, self.euid),
            "another account's": ({"XDG_RUNTIME_DIR": good}, self.other_uid),
        }
        for name, (env, euid) in cases.items():
            with self.subTest(runtime_dir=name):
                paths = self.mod.resolve_capture_paths(env, euid)
                self.assertEqual(paths.directory, f"/tmp/ah-speech-{euid}")
                self.assertNotEqual(os.path.dirname(paths.socket), "/tmp")
                self.assertTrue(paths.owns_directory)

    def test_capture_dir_is_0700_and_log_is_0600(self):
        """The directory is created 0700 and the log 0600, whatever the umask.

        Mutation: the log opened 0644 (the base's mode) without the
        tightening; the directory created 0755 without the tightening.
        """
        _, env = self.runtime_env()
        paths = self.resolved(env)
        with umask(0o022):
            self.mod.append_log_line(paths, '{"text":"one"}\n', self.euid)
            self.mod.append_log_line(paths, '{"text":"two"}\n', self.euid)
        self.assertEqual(mode_of(paths.directory), 0o700)
        self.assertEqual(mode_of(paths.log), 0o600)
        self.assertEqual(self.read_file(paths.log), b'{"text":"one"}\n{"text":"two"}\n')

    def test_loose_capture_dir_and_log_of_ours_are_tightened(self):
        """A pre-existing directory or log of ours that others can read is tightened.

        Mutation: the fchmod tightening removed.
        """
        _, env = self.runtime_env()
        paths = self.resolved(env)
        os.mkdir(paths.directory)
        os.chmod(paths.directory, 0o755)
        self.write_file(paths.log, b"old\n", 0o644)
        self.mod.append_log_line(paths, "new\n", self.euid)
        self.assertEqual(mode_of(paths.directory), 0o700)
        self.assertEqual(mode_of(paths.log), 0o600)
        self.assertEqual(self.read_file(paths.log), b"old\nnew\n")

    def test_explicit_socket_in_a_shared_dir_is_refused(self):
        """`AH_SPEECH_SOCKET` in a sticky world-writable dir (a stand-in for /tmp) is refused.

        The module never creates or loosens a directory it was pointed at,
        and writes no log there.

        Mutation: the private-directory check skipped for explicit paths.
        """
        shared = self.make_dir("shared", 0o1777)
        socket_path = os.path.join(shared, "ah-speech-dispatcher.sock")
        paths = self.mod.resolve_capture_paths({"AH_SPEECH_SOCKET": socket_path}, self.euid)
        self.assertFalse(paths.owns_directory)
        with self.assertRaises(self.mod.UnsafeCapturePath):
            self.mod.append_log_line(paths, "secret\n", self.euid)
        self.assertFalse(os.path.lexists(paths.log))
        self.assertEqual(mode_of(shared), 0o1777)

    def test_planted_symlink_at_the_log_is_refused_not_followed(self):
        """A symbolic link at the log path is refused; its target is untouched.

        Mutation: `O_NOFOLLOW` dropped from the log's open flags.
        """
        _, env = self.runtime_env()
        paths = self.resolved(env)
        os.mkdir(paths.directory, 0o700)
        victim = self.write_file(os.path.join(self.tmp, "victim"), b"before\n", 0o644)
        os.symlink(victim, paths.log)
        with self.assertRaises(self.mod.UnsafeCapturePath):
            self.mod.append_log_line(paths, "secret\n", self.euid)
        self.assertEqual(self.read_file(victim), b"before\n")
        self.assertTrue(os.path.islink(paths.log))

    def test_planted_symlink_at_the_capture_dir_is_refused_not_followed(self):
        """A symbolic link where the private directory belongs is refused.

        Mutation: `O_NOFOLLOW` dropped from the directory's open flags.
        """
        _, env = self.runtime_env()
        paths = self.resolved(env)
        attacker = self.make_dir("attacker")
        os.symlink(attacker, paths.directory)
        with self.assertRaises(self.mod.UnsafeCapturePath):
            self.mod.append_log_line(paths, "secret\n", self.euid)
        self.assertEqual(os.listdir(attacker), [])

    def test_another_accounts_capture_dir_is_refused(self):
        """A capture directory owned by another account is never written into.

        Mutation: the directory's owner check removed.
        """
        directory = os.path.join(self.tmp, "ah-speech")
        paths = self.mod.CapturePaths(os.path.join(directory, "ah-speech-dispatcher.sock"), owns_directory=True)
        os.mkdir(directory, 0o700)  # ours, so not `other_uid`'s
        with self.assertRaises(self.mod.UnsafeCapturePath):
            self.mod.append_log_line(paths, "secret\n", self.other_uid)
        self.assertFalse(os.path.lexists(paths.log))

    def test_another_accounts_log_is_refused(self):
        """A log owned by another account is never appended to.

        Mutation: the log's owner check removed.
        """
        directory = self.make_dir("capture")
        log = self.write_file(os.path.join(directory, "x.sock.log"), b"theirs\n")
        with self.assertRaises(self.mod.UnsafeCapturePath):
            self.mod.append_private_line(log, b"secret\n", self.other_uid)
        self.assertEqual(self.read_file(log), b"theirs\n")

    def test_fifo_at_the_log_fails_instead_of_blocking(self):
        """A FIFO planted at the log path fails at once (`O_NONBLOCK`).

        Mutation: the regular-file check removed and `O_NONBLOCK` dropped
        (the run then hangs until the outer timeout).
        """
        directory = self.make_dir("capture")
        fifo = os.path.join(directory, "x.sock.log")
        os.mkfifo(fifo, 0o600)
        with self.assertRaises(OSError):
            self.mod.append_private_line(fifo, b"secret\n", self.euid)

    def test_connect_refuses_what_is_not_our_socket(self):
        """Only a socket of ours inside the private directory is connected to.

        Mutation: the socket's type and owner check removed.
        """
        _, env = self.runtime_env()
        paths = self.resolved(env)
        os.mkdir(paths.directory, 0o700)
        self.write_file(paths.socket, b"not a socket")
        with self.assertRaises(self.mod.UnsafeCapturePath):
            self.mod.connect_capture_socket(paths, self.euid)

        os.unlink(paths.socket)
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.addCleanup(listener.close)
        listener.bind(paths.socket)
        listener.listen(1)
        with self.assertRaises(self.mod.UnsafeCapturePath):
            self.mod.connect_capture_socket(paths, self.other_uid)
        client = self.mod.connect_capture_socket(paths, self.euid)
        self.assertIsNotNone(client)
        client.close()

    def test_connect_refuses_a_socket_in_an_open_dir(self):
        """A socket in a directory others can enter is not connected to.

        Mutation: the private-directory check removed from connecting.
        """
        open_dir = self.make_dir("open", 0o755)
        socket_path = os.path.join(open_dir, "ah-speech-dispatcher.sock")
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.addCleanup(listener.close)
        listener.bind(socket_path)
        listener.listen(1)
        paths = self.mod.resolve_capture_paths({"AH_SPEECH_SOCKET": socket_path}, self.euid)
        with self.assertRaises(self.mod.UnsafeCapturePath):
            self.mod.connect_capture_socket(paths, self.euid)


# ---------------------------------------------------------------------------
# The macOS provider's file rules, built and driven on any Unix
# ---------------------------------------------------------------------------


def tap_result_codes():
    """The `AH_TAP_*` result codes, as the header defines them."""
    codes = dict(re.findall(r"\b(AH_TAP_[A-Z]+)\s*=\s*(\d+)", TAP_FILES_H.read_text()))
    return {name: int(value) for name, value in codes.items()}


def build_tap_library(out_dir):
    """Compile ah_speech_tap_files.c as a shared library, warnings as errors."""
    compiler = os.environ.get("CC") or shutil.which("cc") or shutil.which("clang") or shutil.which("gcc")
    if not compiler:
        raise RuntimeError("no C compiler (cc, clang or gcc) to build ah_speech_tap_files.c with")
    library = os.path.join(out_dir, "libah_speech_tap_files.so")
    command = [compiler, "-std=c11", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o", library, str(TAP_FILES_C)]
    built = subprocess.run(command, capture_output=True, text=True, check=False)
    if built.returncode != 0:
        raise RuntimeError(f"{' '.join(command)} failed:\n{built.stdout}{built.stderr}")
    lib = ctypes.CDLL(library, use_errno=True)
    uid_t = ctypes.c_uint32
    signatures = {
        "ah_tap_user_temp_root": [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_size_t],
        "ah_tap_ensure_private_dir": [ctypes.c_char_p, uid_t, ctypes.c_int],
        "ah_tap_append_private_file": [ctypes.c_char_p, uid_t, ctypes.c_char_p, ctypes.c_size_t],
        "ah_tap_read_private_file": [
            ctypes.c_char_p,
            uid_t,
            ctypes.c_char_p,
            ctypes.c_size_t,
            ctypes.POINTER(ctypes.c_size_t),
        ],
        "ah_tap_count_lines": [ctypes.c_char_p, uid_t, ctypes.POINTER(ctypes.c_uint64)],
        "ah_tap_check_socket_path": [ctypes.c_char_p, uid_t],
        "ah_tap_check_socket": [ctypes.c_char_p, uid_t],
        "ah_tap_join": [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_char_p, ctypes.c_char_p],
    }
    for name, argtypes in signatures.items():
        function = getattr(lib, name)
        function.argtypes = argtypes
        function.restype = ctypes.c_int
    return lib


class ProviderTapFilesTest(TempDirTestCase):
    @classmethod
    def setUpClass(cls):
        cls.build_dir = tempfile.mkdtemp(prefix="ah-speech-tap-lib-")
        cls.addClassCleanup(shutil.rmtree, cls.build_dir, ignore_errors=True)
        cls.lib = build_tap_library(cls.build_dir)
        codes = tap_result_codes()
        cls.OK = codes["AH_TAP_OK"]
        cls.MISSING = codes["AH_TAP_MISSING"]
        cls.UNSAFE = codes["AH_TAP_UNSAFE"]
        cls.ERROR = codes["AH_TAP_ERROR"]

    # -- helpers ------------------------------------------------------------

    def ensure_dir(self, path, uid, create):
        return self.lib.ah_tap_ensure_private_dir(os.fsencode(path), uid, int(create))

    def append(self, path, uid, data):
        return self.lib.ah_tap_append_private_file(os.fsencode(path), uid, data, len(data))

    def read(self, path, uid, cap=4096):
        buf = ctypes.create_string_buffer(cap)
        length = ctypes.c_size_t(0)
        result = self.lib.ah_tap_read_private_file(os.fsencode(path), uid, buf, cap, ctypes.byref(length))
        return result, buf.raw[: length.value] if result == self.OK else None

    def temp_root(self, temp_dir):
        out = ctypes.create_string_buffer(1024)
        result = self.lib.ah_tap_user_temp_root(temp_dir.encode(), out, len(out))
        return result, out.value.decode() if result == self.OK else None

    # -- the per-user temporary directory ----------------------------------

    def test_user_temp_root_names_the_per_user_dir_sandboxed_or_not(self):
        """The provider and `ah` name the same per-user directory.

        In the App Sandbox `confstr(_CS_DARWIN_USER_TEMP_DIR)` adds the
        container's id below `T/`; the root drops it. Anything else is refused.
        """
        base = "/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T"
        cases = [
            (base + "/", self.OK, base + "/"),
            (base, self.OK, base + "/"),
            (base + "/com.example.AgentHarborSpeechProvider.Extension/", self.OK, base + "/"),
            (base + "/com.example.AgentHarborSpeechProvider.Extension", self.OK, base + "/"),
            (base + "/a/b/", self.UNSAFE, None),
            (base + "/../", self.UNSAFE, None),
            (base + "/./", self.UNSAFE, None),
            ("var/folders/zz/T/", self.UNSAFE, None),
            ("/var/folders/zz/abc/Temp/", self.UNSAFE, None),
            ("/tmp/", self.UNSAFE, None),
            ("", self.UNSAFE, None),
        ]
        for temp_dir, expected, root in cases:
            with self.subTest(temp_dir=temp_dir):
                self.assertEqual(self.temp_root(temp_dir), (expected, root))

    # -- the private directory ----------------------------------------------

    def test_private_dir_is_created_0700(self):
        """Mutation: the directory created 0755 without the tightening."""
        directory = os.path.join(self.tmp, "ah-speech")
        with umask(0o022):
            self.assertEqual(self.ensure_dir(directory, self.euid, True), self.OK)
        self.assertEqual(mode_of(directory), 0o700)

    def test_open_private_dir_is_tightened_only_when_it_is_ours_to_create(self):
        """Mutation: an open directory accepted as private."""
        directory = self.make_dir("ah-speech", 0o755)
        self.assertEqual(self.ensure_dir(directory, self.euid, False), self.UNSAFE)
        self.assertEqual(mode_of(directory), 0o755)
        self.assertEqual(self.ensure_dir(directory, self.euid, True), self.OK)
        self.assertEqual(mode_of(directory), 0o700)

    def test_shared_tmp_like_dir_is_never_private(self):
        """A sticky world-writable directory (the shared /tmp) is refused.

        Mutation: the group/other mode check removed.
        """
        shared = self.make_dir("shared", 0o1777)
        self.assertEqual(self.ensure_dir(shared, self.euid, False), self.UNSAFE)

    def test_private_dir_symlink_or_another_accounts_dir_is_refused(self):
        """Mutation: `O_NOFOLLOW` dropped, or the owner check removed."""
        target = self.make_dir("target")
        link = os.path.join(self.tmp, "ah-speech")
        os.symlink(target, link)
        self.assertEqual(self.ensure_dir(link, self.euid, True), self.UNSAFE)
        self.assertEqual(self.ensure_dir(link, self.euid, False), self.UNSAFE)
        self.assertEqual(self.ensure_dir(target, self.other_uid, True), self.UNSAFE)
        self.assertEqual(self.ensure_dir(os.path.join(self.tmp, "absent"), self.euid, False), self.MISSING)

    # -- the capture log ----------------------------------------------------

    def test_log_is_created_0600_and_appended(self):
        """Mutation: the log opened 0644 (the base's mode) without the tightening."""
        log = os.path.join(self.make_dir("capture"), "ah-speech-voiceover.sock.log")
        with umask(0o022):
            self.assertEqual(self.append(log, self.euid, b"one\n"), self.OK)
            self.assertEqual(self.append(log, self.euid, b"two\n"), self.OK)
        self.assertEqual(mode_of(log), 0o600)
        self.assertEqual(self.read_file(log), b"one\ntwo\n")
        count = ctypes.c_uint64(99)
        self.assertEqual(self.lib.ah_tap_count_lines(os.fsencode(log), self.euid, ctypes.byref(count)), self.OK)
        self.assertEqual(count.value, 2)

    def test_loose_log_of_ours_is_tightened(self):
        """Mutation: the fchmod tightening removed."""
        log = self.write_file(os.path.join(self.make_dir("capture"), "x.sock.log"), b"old\n", 0o644)
        self.assertEqual(self.append(log, self.euid, b"new\n"), self.OK)
        self.assertEqual(mode_of(log), 0o600)

    def test_planted_symlink_at_the_log_is_refused_not_followed(self):
        """Mutation: `O_NOFOLLOW` dropped from the log's open flags."""
        directory = self.make_dir("capture")
        victim = self.write_file(os.path.join(self.tmp, "victim"), b"before\n", 0o644)
        log = os.path.join(directory, "x.sock.log")
        os.symlink(victim, log)
        self.assertEqual(self.append(log, self.euid, b"secret\n"), self.UNSAFE)
        self.assertEqual(self.read_file(victim), b"before\n")

    def test_another_accounts_log_or_a_fifo_is_refused(self):
        """Mutation: the owner check removed; the regular-file check removed."""
        directory = self.make_dir("capture")
        log = self.write_file(os.path.join(directory, "x.sock.log"), b"theirs\n")
        self.assertEqual(self.append(log, self.other_uid, b"secret\n"), self.UNSAFE)
        self.assertEqual(self.read_file(log), b"theirs\n")
        count = ctypes.c_uint64(0)
        self.assertEqual(
            self.lib.ah_tap_count_lines(os.fsencode(log), self.other_uid, ctypes.byref(count)), self.UNSAFE
        )
        fifo = os.path.join(directory, "fifo.sock.log")
        os.mkfifo(fifo, 0o600)
        self.assertEqual(self.append(fifo, self.euid, b"secret\n"), self.UNSAFE)

    # -- the configuration `ah desktop sr-start` publishes ------------------

    def test_own_private_config_is_read(self):
        config = self.write_file(os.path.join(self.make_dir("ah-speech"), "ah-speech-provider.json"), b'{"socket":"/x"}')
        self.assertEqual(self.read(config, self.euid), (self.OK, b'{"socket":"/x"}'))
        self.assertEqual(self.read(os.path.join(self.tmp, "absent.json"), self.euid), (self.MISSING, None))

    def test_planted_symlink_at_the_config_is_refused_not_followed(self):
        """A symbolic link at the config path is never followed, even to a file of ours.

        Mutation: `O_NOFOLLOW` dropped from the config's open flags.
        """
        directory = self.make_dir("ah-speech")
        decoy = self.write_file(os.path.join(self.tmp, "decoy.json"), b'{"socket":"/tmp/attacker.sock"}')
        config = os.path.join(directory, "ah-speech-provider.json")
        os.symlink(decoy, config)
        self.assertEqual(self.read(config, self.euid), (self.UNSAFE, None))

    def test_pre_created_config_is_not_honoured(self):
        """A config others could have written -- loose mode, or another owner -- is ignored.

        Mutation: the private-mode check removed; the owner check removed.
        """
        directory = self.make_dir("ah-speech")
        config = self.write_file(
            os.path.join(directory, "ah-speech-provider.json"), b'{"socket":"/tmp/attacker.sock"}', 0o644
        )
        self.assertEqual(self.read(config, self.euid), (self.UNSAFE, None))
        os.chmod(config, 0o600)
        self.assertEqual(self.read(config, self.other_uid), (self.UNSAFE, None))

    def test_oversized_config_is_an_error(self):
        config = self.write_file(os.path.join(self.make_dir("ah-speech"), "c.json"), b"x" * 64)
        self.assertEqual(self.read(config, self.euid, cap=16)[0], self.ERROR)

    # -- the capture socket -------------------------------------------------

    def test_socket_must_be_in_a_private_dir(self):
        """The socket path a config names must be in a 0700 directory of ours.

        Mutation: the parent check removed from the socket-path check.
        """
        private = self.make_dir("ah-speech")
        shared = self.make_dir("shared", 0o1777)
        cases = {
            os.path.join(private, "ah-speech-voiceover.sock"): self.OK,
            os.path.join(shared, "ah-speech-voiceover.sock"): self.UNSAFE,
            "relative/ah-speech-voiceover.sock": self.UNSAFE,
            private + "/": self.UNSAFE,
            os.path.join(private, "x" * 200): self.ERROR,
        }
        for path, expected in cases.items():
            with self.subTest(socket=path):
                self.assertEqual(self.lib.ah_tap_check_socket_path(path.encode(), self.euid), expected)
        self.assertEqual(
            self.lib.ah_tap_check_socket_path(os.path.join(private, "s.sock").encode(), self.other_uid), self.UNSAFE
        )

    def test_only_our_socket_is_connected_to(self):
        """Mutation: the socket's type check removed."""
        private = self.make_dir("ah-speech")
        path = os.path.join(private, "ah-speech-voiceover.sock")
        self.assertEqual(self.lib.ah_tap_check_socket(path.encode(), self.euid), self.MISSING)
        self.write_file(path, b"not a socket")
        self.assertEqual(self.lib.ah_tap_check_socket(path.encode(), self.euid), self.UNSAFE)
        os.unlink(path)
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.addCleanup(listener.close)
        listener.bind(path)
        self.assertEqual(self.lib.ah_tap_check_socket(path.encode(), self.euid), self.OK)
        self.assertEqual(self.lib.ah_tap_check_socket(path.encode(), self.other_uid), self.UNSAFE)


# ---------------------------------------------------------------------------
# The provider's source and entitlements
# ---------------------------------------------------------------------------

# An `os_log` family call: the log handle, then one or more adjacent string
# literals that make up the format.
_OS_LOG_CALL = re.compile(r"\bos_log(?:_[a-z]+)?\s*\(\s*[^,()]+,\s*((?:\"(?:[^\"\\]|\\.)*\"\s*)+)")
_STRING_LITERAL = re.compile(r"\"((?:[^\"\\]|\\.)*)\"")


def os_log_formats(source):
    """Every `os_log*` format string in `source`, adjacent literals joined."""
    return ["".join(_STRING_LITERAL.findall(match.group(1))) for match in _OS_LOG_CALL.finditer(source)]


class ProviderSourceTest(unittest.TestCase):
    def test_no_os_log_format_makes_content_public(self):
        """No `os_log` format in the provider uses `%{public}`; SSML is `%{private}@`.

        The unified log is readable by every admin account and is collected
        by sysdiagnose, so the SSML (the text being spoken) must stay
        redacted.

        Mutation: the base's `ssml=%{public}@`.
        """
        # The parser is not vacuous: it sees a `%{public}` and joins literals.
        sample = 'os_log(OS_LOG_DEFAULT, "a=%{public}@", x);\nos_log_error(h,\n  "b=%d " "c=%{public}s", 1, y);'
        self.assertEqual(os_log_formats(sample), ["a=%{public}@", "b=%d c=%{public}s"])

        formats = os_log_formats(PROVIDER_M.read_text())
        self.assertTrue(formats, "no os_log call found in the provider")
        public = [fmt for fmt in formats if "%{public" in fmt]
        self.assertEqual(public, [])
        ssml = [fmt for fmt in formats if "ssml=" in fmt]
        self.assertEqual(ssml, ["ah-speech-provider: ssml=%{private}@"])

    def test_provider_paths_come_from_the_private_dir(self):
        """The provider no longer names a path in the shared /tmp.

        Mutation: the base's `kAHDefaultSocketPath = @"/tmp/..."`.
        """
        source = PROVIDER_M.read_text()
        self.assertNotRegex(source, r'@"/(private/)?tmp/')
        for name in ("AH_TAP_PRIVATE_DIR_NAME", "AH_TAP_SOCKET_FILE_NAME", "AH_TAP_CONFIG_FILE_NAME"):
            self.assertIn(name, source)
        self.assertIn("_CS_DARWIN_USER_TEMP_DIR", source)

    def test_private_dir_name_agrees_between_the_taps(self):
        header = TAP_FILES_H.read_text()
        names = dict(re.findall(r'#define (AH_TAP_[A-Z_]+_NAME) "([^"]*)"', header))
        self.assertEqual(names["AH_TAP_PRIVATE_DIR_NAME"], load_module().PRIVATE_DIR_NAME)
        self.assertEqual(names["AH_TAP_SOCKET_FILE_NAME"], "ah-speech-voiceover.sock")
        self.assertEqual(names["AH_TAP_CONFIG_FILE_NAME"], "ah-speech-provider.json")

    def test_sandbox_exception_excludes_the_shared_tmp(self):
        """The extension's file exception no longer opens the shared /tmp.

        Mutation: the base's `/tmp/` and `/private/tmp/` exception entries.
        """
        with open(ENTITLEMENTS, "rb") as handle:
            entitlements = plistlib.load(handle)
        key = "com.apple.security.temporary-exception.files.absolute-path.read-write"
        paths = entitlements[key]
        self.assertTrue(paths)
        for path in paths:
            with self.subTest(path=path):
                self.assertFalse(path.rstrip("/") in ("/tmp", "/private/tmp"), path)
                self.assertTrue(path.startswith(("/var/folders/", "/private/var/folders/")), path)
        self.assertTrue(entitlements["com.apple.security.app-sandbox"])


def main():
    log_dir = os.environ.get("AH_TEST_LOG_DIR") or tempfile.gettempdir()
    os.makedirs(log_dir, exist_ok=True)
    fd, log_path = tempfile.mkstemp(prefix="speech_tap_files_test-", suffix=".log", dir=log_dir)
    suite = unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__])
    if len(sys.argv) > 1:
        suite = unittest.defaultTestLoader.loadTestsFromNames(sys.argv[1:], sys.modules[__name__])
    with os.fdopen(fd, "w") as log:
        result = unittest.TextTestRunner(stream=log, verbosity=2).run(suite)
    summary = f"{result.testsRun} tests, {len(result.failures)} failures, {len(result.errors)} errors"
    if result.wasSuccessful():
        print(f"ok: {summary}")
        return 0
    print(f"FAILED: {summary}; log: {log_path} ({os.path.getsize(log_path)} bytes)")
    return 1


if __name__ == "__main__":
    sys.exit(main())
