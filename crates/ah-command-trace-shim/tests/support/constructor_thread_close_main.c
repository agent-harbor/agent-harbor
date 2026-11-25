// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `dlopen`s the library named by argv[1] (`constructor_thread_close_lib.c`)
// and exits with the status its constructor recorded: 0 when the constructor
// finished with a thread that closed a descriptor. Built by
// `tests/dlopen_constructor_thread.rs`; `dotnet` loading `liblttng-ust.so.0`
// through `libcoreclr.so` is the program it stands for.
//
// argv[2] is `close-first` or `no-close-first`. With `close-first` the main
// thread opens and closes a descriptor before the `dlopen`, as `dotnet` has
// long before it loads CoreCLR, so the thread's `close` is not the first
// `close` of the process. With `no-close-first` it is.
//
// When `CONSTRUCTOR_THREAD_CLOSE_EXPECT_PRELOADED` names a library, the
// program first checks that the dynamic loader has it loaded (the shim the
// test preloads), so a preload the loader skipped, which it reports on stderr
// and otherwise ignores, fails the run instead of passing it without the shim.
//
// Exit codes: 0 success; 2-5 the constructor's own failures (see the
// library); 10 bad arguments; 11 `dlopen` failed; 12 the status symbol is
// missing; 13 the constructor never ran; 14 the first `close` failed; 15 the
// expected preloaded library is not loaded.

#include <dlfcn.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
  if (argc != 3 || (strcmp(argv[2], "close-first") != 0 && strcmp(argv[2], "no-close-first") != 0)) {
    fprintf(stderr, "usage: %s <library> close-first|no-close-first\n", argv[0]);
    return 10;
  }
  // `RTLD_NOLOAD` only looks the object up, by the same name `LD_PRELOAD`
  // gave it; this runs on the main thread before the `dlopen` below, so the
  // loader lock it takes is free.
  const char *expected = getenv("CONSTRUCTOR_THREAD_CLOSE_EXPECT_PRELOADED");
  if (expected != NULL) {
    void *preloaded = dlopen(expected, RTLD_NOW | RTLD_NOLOAD);
    if (preloaded == NULL) {
      fprintf(stderr, "%s is not loaded: %s\n", expected, dlerror());
      return 15;
    }
    dlclose(preloaded);
  }
  if (strcmp(argv[2], "close-first") == 0) {
    int fd = open("/dev/null", O_RDONLY | O_CLOEXEC);
    if (fd < 0 || close(fd) != 0) {
      return 14;
    }
  }
  void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
  if (library == NULL) {
    fprintf(stderr, "dlopen %s: %s\n", argv[1], dlerror());
    return 11;
  }
  int *status = (int *)dlsym(library, "constructor_thread_close_status");
  if (status == NULL) {
    fprintf(stderr, "dlsym constructor_thread_close_status: %s\n", dlerror());
    return 12;
  }
  if (*status < 0) {
    return 13;
  }
  return *status;
}
