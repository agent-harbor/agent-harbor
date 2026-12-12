// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// File handling for the macOS speech-provider tap. Plain POSIX C, so that it
// builds and is tested on Linux too; see ah_speech_tap_files.h for the
// contract and tests/computer-use/speech_tap_files_test.py for the tests.

// A strict C mode hides POSIX.1-2008 (O_NOFOLLOW, O_DIRECTORY, fchmod, lstat)
// in glibc's headers; the macOS SDK exposes it by default, and defining this
// there would hide Darwin's own additions instead.
#if !defined(__APPLE__) && !defined(_POSIX_C_SOURCE)
#define _POSIX_C_SOURCE 200809L
#endif

#include "ah_speech_tap_files.h"

#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#ifndef O_CLOEXEC
#define O_CLOEXEC 0
#endif

// Permission bits that let another account into a directory or file.
#define AH_TAP_GROUP_OTHER_BITS 0077

// Close `fd` without letting close(2) overwrite the errno a failure set.
static void ah_tap_close(int fd) {
  int saved = errno;
  close(fd);
  errno = saved;
}

// Classify an open(2) failure. O_NOFOLLOW refuses a symbolic link with ELOOP
// (EMLINK on the BSDs), O_DIRECTORY a non-directory with ENOTDIR, and
// O_NONBLOCK a FIFO without a reader with ENXIO: each is a path the tap must
// not use. A missing path is reported as such; the rest are errors.
static int ah_tap_open_failure(void) {
  switch (errno) {
  case ENOENT:
    return AH_TAP_MISSING;
  case ELOOP:
  case EMLINK:
  case ENOTDIR:
  case ENXIO:
#ifdef EOPNOTSUPP
  case EOPNOTSUPP:
#endif
    return AH_TAP_UNSAFE;
  default:
    return AH_TAP_ERROR;
  }
}

// Whether the open descriptor `fd` is `uid`'s own regular file, and, with
// `private_mode`, one with no group or other permission bits.
static int ah_tap_check_own_regular(int fd, uid_t uid, int private_mode, struct stat *st) {
  if (fstat(fd, st) != 0) {
    return AH_TAP_ERROR;
  }
  if (!S_ISREG(st->st_mode) || st->st_uid != uid) {
    return AH_TAP_UNSAFE;
  }
  if (private_mode && (st->st_mode & AH_TAP_GROUP_OTHER_BITS) != 0) {
    return AH_TAP_UNSAFE;
  }
  return AH_TAP_OK;
}

int ah_tap_user_temp_root(const char *temp_dir, char *out, size_t cap) {
  if (temp_dir == NULL || out == NULL || cap == 0 || temp_dir[0] != '/') {
    errno = EINVAL;
    return AH_TAP_UNSAFE;
  }
  // The first component named exactly `T`. The components before it are
  // `var`, `folders` and two base-32 names that never hold an upper-case
  // letter, so this is dirhelper's `T/`.
  const char *t = NULL;
  for (const char *p = temp_dir; (p = strstr(p, "/T")) != NULL; p += 2) {
    if (p[2] == '/' || p[2] == '\0') {
      t = p;
      break;
    }
  }
  if (t == NULL) {
    errno = EINVAL;
    return AH_TAP_UNSAFE;
  }
  // After it: nothing, or exactly one component (the sandbox container's
  // id), with or without a trailing slash, and never `.` or `..`.
  const char *rest = t + 2;
  if (*rest == '/') {
    rest++;
  }
  if (*rest != '\0') {
    const char *end = strchr(rest, '/');
    size_t len = end != NULL ? (size_t)(end - rest) : strlen(rest);
    int dots = (len == 1 && rest[0] == '.') || (len == 2 && rest[0] == '.' && rest[1] == '.');
    if (dots || (end != NULL && end[1] != '\0')) {
      errno = EINVAL;
      return AH_TAP_UNSAFE;
    }
  }
  size_t root_len = (size_t)(t - temp_dir) + 2;  // through the `T`
  if (root_len + 2 > cap) {                       // plus '/' and NUL
    errno = ENAMETOOLONG;
    return AH_TAP_ERROR;
  }
  memcpy(out, temp_dir, root_len);
  out[root_len] = '/';
  out[root_len + 1] = '\0';
  return AH_TAP_OK;
}

int ah_tap_ensure_private_dir(const char *dir, uid_t uid, int create) {
  if (dir == NULL || dir[0] == '\0') {
    errno = EINVAL;
    return AH_TAP_ERROR;
  }
  if (create && mkdir(dir, 0700) != 0 && errno != EEXIST) {
    return errno == ENOENT ? AH_TAP_MISSING : AH_TAP_ERROR;
  }
  // O_NOFOLLOW: a symbolic link is not this user's directory, wherever it
  // points. Every check below, and the chmod, is made through this one
  // descriptor, so the directory cannot be swapped in between.
  int fd = open(dir, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
  if (fd < 0) {
    return ah_tap_open_failure();
  }
  struct stat st;
  int result = AH_TAP_OK;
  if (fstat(fd, &st) != 0) {
    result = AH_TAP_ERROR;
  } else if (!S_ISDIR(st.st_mode) || st.st_uid != uid) {
    result = AH_TAP_UNSAFE;
  } else if ((st.st_mode & AH_TAP_GROUP_OTHER_BITS) != 0) {
    // Only a directory we may create is ours by name, and so ours to
    // tighten; any other must already be private.
    if (!create) {
      result = AH_TAP_UNSAFE;
    } else if (fchmod(fd, 0700) != 0) {
      result = AH_TAP_ERROR;
    }
  }
  ah_tap_close(fd);
  return result;
}

int ah_tap_append_private_file(const char *path, uid_t uid, const void *data, size_t len) {
  if (path == NULL || (data == NULL && len > 0)) {
    errno = EINVAL;
    return AH_TAP_ERROR;
  }
  int fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC, 0600);
  if (fd < 0) {
    return ah_tap_open_failure();
  }
  struct stat st;
  int result = ah_tap_check_own_regular(fd, uid, 0, &st);
  // A log of ours from before the tap created it 0600 is tightened, not
  // refused: it is ours, and refusing would only lose the capture.
  if (result == AH_TAP_OK && (st.st_mode & AH_TAP_GROUP_OTHER_BITS) != 0 && fchmod(fd, 0600) != 0) {
    result = AH_TAP_ERROR;
  }
  const char *cursor = data;
  size_t left = len;
  while (result == AH_TAP_OK && left > 0) {
    ssize_t written = write(fd, cursor, left);
    if (written < 0) {
      if (errno == EINTR) {
        continue;
      }
      result = AH_TAP_ERROR;
    } else {
      cursor += written;
      left -= (size_t)written;
    }
  }
  ah_tap_close(fd);
  return result;
}

int ah_tap_read_private_file(const char *path, uid_t uid, char *buf, size_t cap, size_t *out_len) {
  if (path == NULL || buf == NULL || cap == 0) {
    errno = EINVAL;
    return AH_TAP_ERROR;
  }
  buf[0] = '\0';
  if (out_len != NULL) {
    *out_len = 0;
  }
  int fd = open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
  if (fd < 0) {
    return ah_tap_open_failure();
  }
  struct stat st;
  int result = ah_tap_check_own_regular(fd, uid, 1, &st);
  size_t total = 0;
  while (result == AH_TAP_OK && total < cap - 1) {
    ssize_t got = read(fd, buf + total, cap - 1 - total);
    if (got < 0) {
      if (errno == EINTR) {
        continue;
      }
      result = AH_TAP_ERROR;
    } else if (got == 0) {
      break;
    } else {
      total += (size_t)got;
    }
  }
  if (result == AH_TAP_OK && total == cap - 1) {
    // The buffer is full: the file is only acceptable if this was all of it.
    char probe;
    ssize_t got;
    do {
      got = read(fd, &probe, 1);
    } while (got < 0 && errno == EINTR);
    if (got != 0) {
      if (got > 0) {
        errno = EFBIG;
      }
      result = AH_TAP_ERROR;
    }
  }
  ah_tap_close(fd);
  if (result != AH_TAP_OK) {
    buf[0] = '\0';
    return result;
  }
  buf[total] = '\0';
  if (out_len != NULL) {
    *out_len = total;
  }
  return AH_TAP_OK;
}

int ah_tap_count_lines(const char *path, uid_t uid, uint64_t *out_count) {
  if (path == NULL || out_count == NULL) {
    errno = EINVAL;
    return AH_TAP_ERROR;
  }
  *out_count = 0;
  int fd = open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
  if (fd < 0) {
    int failure = ah_tap_open_failure();
    return failure == AH_TAP_MISSING ? AH_TAP_OK : failure;
  }
  struct stat st;
  int result = ah_tap_check_own_regular(fd, uid, 0, &st);
  uint64_t count = 0;
  char chunk[4096];
  while (result == AH_TAP_OK) {
    ssize_t got = read(fd, chunk, sizeof(chunk));
    if (got < 0) {
      if (errno == EINTR) {
        continue;
      }
      result = AH_TAP_ERROR;
    } else if (got == 0) {
      break;
    } else {
      for (ssize_t i = 0; i < got; i++) {
        count += chunk[i] == '\n';
      }
    }
  }
  ah_tap_close(fd);
  if (result == AH_TAP_OK) {
    *out_count = count;
  }
  return result;
}

int ah_tap_check_socket_path(const char *socket_path, uid_t uid) {
  if (socket_path == NULL || socket_path[0] != '/') {
    errno = EINVAL;
    return AH_TAP_UNSAFE;
  }
  struct sockaddr_un addr;
  size_t len = strlen(socket_path);
  if (len >= sizeof(addr.sun_path)) {
    errno = ENAMETOOLONG;
    return AH_TAP_ERROR;
  }
  if (socket_path[len - 1] == '/') {
    errno = EINVAL;
    return AH_TAP_UNSAFE;
  }
  char dir[sizeof(addr.sun_path)];
  memcpy(dir, socket_path, len + 1);
  char *slash = strrchr(dir, '/');
  // `/name`: the directory is `/` itself.
  slash[slash == dir ? 1 : 0] = '\0';
  return ah_tap_ensure_private_dir(dir, uid, 0);
}

int ah_tap_check_socket(const char *socket_path, uid_t uid) {
  int result = ah_tap_check_socket_path(socket_path, uid);
  if (result != AH_TAP_OK) {
    return result;
  }
  struct stat st;
  if (lstat(socket_path, &st) != 0) {
    return errno == ENOENT ? AH_TAP_MISSING : AH_TAP_ERROR;
  }
  if (!S_ISSOCK(st.st_mode) || st.st_uid != uid) {
    return AH_TAP_UNSAFE;
  }
  return AH_TAP_OK;
}

int ah_tap_join(char *out, size_t cap, const char *dir, const char *name) {
  if (out == NULL || dir == NULL || name == NULL || cap == 0) {
    errno = EINVAL;
    return AH_TAP_ERROR;
  }
  size_t dir_len = strlen(dir);
  size_t name_len = strlen(name);
  size_t slash = dir_len > 0 && dir[dir_len - 1] != '/' ? 1 : 0;
  if (dir_len + slash + name_len + 1 > cap) {
    errno = ENAMETOOLONG;
    return AH_TAP_ERROR;
  }
  memcpy(out, dir, dir_len);
  if (slash) {
    out[dir_len] = '/';
  }
  memcpy(out + dir_len + slash, name, name_len + 1);
  return AH_TAP_OK;
}
