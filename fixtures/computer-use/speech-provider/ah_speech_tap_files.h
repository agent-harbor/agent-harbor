// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// File handling for the macOS speech-provider tap (`ah_speech_provider.m`).
//
// Everything VoiceOver says passes through the tap, so where it writes is a
// security boundary: the capture directory must be one only this user can
// enter, the log must be this user's own 0600 file, and the configuration
// `ah desktop sr-start` publishes must be one this user wrote. These rules
// live here, in plain POSIX C rather than Objective-C, so that they can be
// compiled and exercised on any Unix: tests/computer-use/speech_tap_files_test.py
// builds this file on Linux and drives it through ctypes. `ah` itself
// (crates/ah-cli/src/use_cmd/desktop/speech.rs) must keep to the same contract.
//
// Every function takes the uid whose files it may use rather than calling
// geteuid() itself, so the tests can stand in for "another account" without
// being root.

#ifndef AH_SPEECH_TAP_FILES_H
#define AH_SPEECH_TAP_FILES_H

#include <stddef.h>
#include <stdint.h>
#include <sys/types.h>

// The private directory's name and the files in it. `ah` must use the same
// names (speech.rs), and the Linux module the same directory name
// (`PRIVATE_DIR_NAME` in ah-agent-harbor.py); the test pins both.
#define AH_TAP_PRIVATE_DIR_NAME "ah-speech"
#define AH_TAP_SOCKET_FILE_NAME "ah-speech-voiceover.sock"
#define AH_TAP_CONFIG_FILE_NAME "ah-speech-provider.json"

// The largest configuration the tap reads. It holds one socket path.
#define AH_TAP_CONFIG_MAX_BYTES 4096

enum {
  // Done; or, for a check, the path is safe to use.
  AH_TAP_OK = 0,
  // The path does not exist.
  AH_TAP_MISSING = 1,
  // The path exists but another account could read, replace or redirect
  // it: a symbolic link, a file of someone else's, a mode open to others.
  // Never used, never followed.
  AH_TAP_UNSAFE = 2,
  // Any other failure; errno says which.
  AH_TAP_ERROR = 3,
};

// The per-user temporary directory, from a `confstr(_CS_DARWIN_USER_TEMP_DIR)`
// value: the prefix through its first component named `T`, with a trailing
// slash. An ordinary process gets `/var/folders/xx/yyy/T/` itself; inside the
// App Sandbox -- where the tap runs -- Libc's dirhelper appends the
// container's id (`/var/folders/xx/yyy/T/<container-id>/`), and that one
// extra component is dropped, so the tap and `ah` name the same directory.
// Anything else (a relative path, no `T` component, more than one component
// after it) is AH_TAP_UNSAFE: the tap then captures nothing rather than
// guess. See `_dirhelper` in Libc's darwin/_dirhelper.c (opensource.apple.com).
int ah_tap_user_temp_root(const char *temp_dir, char *out, size_t cap);

// Make sure `dir` is a real directory (not a symbolic link) owned by `uid`
// with no group or other permission bits. With `create`, a missing
// directory is made 0700 and an existing one of `uid`'s that is open to
// others is tightened to 0700; without it, the directory must already be
// private. Checks and tightening go through one descriptor.
int ah_tap_ensure_private_dir(const char *dir, uid_t uid, int create);

// Append `len` bytes to `path`, creating it 0600. A symbolic link is
// refused (O_NOFOLLOW), a FIFO fails instead of blocking (O_NONBLOCK), and
// nothing is written unless the descriptor is `uid`'s own regular file.
// A looser file of `uid`'s is tightened to 0600.
int ah_tap_append_private_file(const char *path, uid_t uid, const void *data, size_t len);

// Read `path` into `buf` (NUL-terminated, at most `cap - 1` bytes), and only
// if it is `uid`'s own regular file with no group or other permission bits.
// A symbolic link is refused, never followed: a configuration another
// account planted, or pointed somewhere, is never honoured.
int ah_tap_read_private_file(const char *path, uid_t uid, char *buf, size_t cap, size_t *out_len);

// Count the newlines in `path` (the capture log), if it is `uid`'s own
// regular file; never through a symbolic link. A missing file counts 0.
int ah_tap_count_lines(const char *path, uid_t uid, uint64_t *out_count);

// Whether `socket_path` may be named as the capture socket: an absolute path
// that fits in `sockaddr_un.sun_path`, in a private directory of `uid`'s.
int ah_tap_check_socket_path(const char *socket_path, uid_t uid);

// Whether `socket_path` may be connected to: ah_tap_check_socket_path, and
// the entry itself is a socket of `uid`'s (AH_TAP_MISSING if absent).
int ah_tap_check_socket(const char *socket_path, uid_t uid);

// `dir` + "/" + `name` into `out`; AH_TAP_ERROR (ENAMETOOLONG) if it does
// not fit in `cap`.
int ah_tap_join(char *out, size_t cap, const char *dir, const char *name);

#endif  // AH_SPEECH_TAP_FILES_H
