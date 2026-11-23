// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A shared library whose constructor waits for a thread that calls `close`
// (Linux, glibc). Built and `dlopen`ed by `tests/dlopen_constructor_thread.rs`
// through `constructor_thread_close_main.c`.
//
// It is the shape of LTTng-UST's start-up, reduced to what matters to the
// command-trace shim. CoreCLR `dlopen`s `liblttng-ust.so.0`; its constructor
// (`lttng_ust_init`) starts the `lttng-ust` listener threads and waits for
// them while still inside `dlopen`, and a listener calls `close` on a socket
// it opened (`ustcomm_connect_unix_sock`). `dlopen` holds glibc's
// `GL(dl_load_lock)` for the whole of a constructor, so anything the new
// thread does that takes that lock waits for the constructor, which waits for
// the thread. LTTng-UST waits through its own mutex (`ust_lock`); a join is
// the same wait without the timing it depends on.
//
// Exit codes are left to the program: the constructor records how it went in
// `constructor_thread_close_status`, which `constructor_thread_close_main.c`
// reads with `dlsym` once `dlopen` returns.

#include <pthread.h>
#include <sys/socket.h>
#include <unistd.h>

// 0 when the thread's `close` succeeded and the constructor joined it; a
// distinct positive value for each step that failed. -1 until the
// constructor has run.
int constructor_thread_close_status = -1;

static void *close_on_a_new_thread(void *arg) {
  int fd = *(int *)arg;
  // The first thing this thread does: the shim's `close` hook is the first
  // code of the shim that runs on it, as on LTTng-UST's listener.
  return (void *)(long)(close(fd) == 0 ? 0 : 1);
}

__attribute__((constructor)) static void start_and_wait_for_a_closing_thread(void) {
  int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
  if (fd < 0) {
    constructor_thread_close_status = 2;
    return;
  }
  pthread_t thread;
  if (pthread_create(&thread, NULL, close_on_a_new_thread, &fd) != 0) {
    close(fd);
    constructor_thread_close_status = 3;
    return;
  }
  void *result = NULL;
  if (pthread_join(thread, &result) != 0) {
    constructor_thread_close_status = 4;
    return;
  }
  constructor_thread_close_status = result == NULL ? 0 : 5;
}
