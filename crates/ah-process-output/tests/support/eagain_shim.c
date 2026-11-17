// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A fault-injection library for the transient-EAGAIN tests (agent-harbor
// #679), loaded with LD_PRELOAD. It makes the first AH_FAULT_POLL_EAGAIN
// calls of poll(2) and the first AH_FAULT_EPOLL_EAGAIN calls of
// epoll_wait(2) fail with EAGAIN, as the kernel does when it is short of
// memory for them, then passes calls through. Thread starts
// (pthread_create) fail the same way once the test arms them with
// ah_eagain_shim_fail_threads, after its own threads are running. It takes itself out of
// LD_PRELOAD when loaded, so the processes the test program starts run
// unaffected.

#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <sys/epoll.h>

static atomic_long poll_failures;
static atomic_long epoll_failures;
static atomic_long thread_failures;

__attribute__((constructor)) static void eagain_shim_init(void) {
  const char *value = getenv("AH_FAULT_POLL_EAGAIN");
  atomic_store(&poll_failures, value ? atol(value) : 0);
  value = getenv("AH_FAULT_EPOLL_EAGAIN");
  atomic_store(&epoll_failures, value ? atol(value) : 0);
  unsetenv("LD_PRELOAD");
}

// Whether this call fails: while `failures` is above zero, taking one.
static int take_failure(atomic_long *failures) {
  long left = atomic_load(failures);
  while (left > 0) {
    if (atomic_compare_exchange_weak(failures, &left, left - 1)) {
      return 1;
    }
  }
  return 0;
}

int poll(struct pollfd *fds, nfds_t nfds, int timeout) {
  static int (*next)(struct pollfd *, nfds_t, int);
  if (take_failure(&poll_failures)) {
    errno = EAGAIN;
    return -1;
  }
  if (!next) {
    next = (int (*)(struct pollfd *, nfds_t, int))dlsym(RTLD_NEXT, "poll");
  }
  return next(fds, nfds, timeout);
}

int epoll_wait(int epfd, struct epoll_event *events, int maxevents, int timeout) {
  static int (*next)(int, struct epoll_event *, int, int);
  if (take_failure(&epoll_failures)) {
    errno = EAGAIN;
    return -1;
  }
  if (!next) {
    next = (int (*)(int, struct epoll_event *, int, int))dlsym(RTLD_NEXT, "epoll_wait");
  }
  return next(epfd, events, maxevents, timeout);
}

// Make the next `count` thread starts fail with EAGAIN.
void ah_eagain_shim_fail_threads(long count) { atomic_store(&thread_failures, count); }

int pthread_create(pthread_t *thread, const pthread_attr_t *attr, void *(*start)(void *),
                   void *arg) {
  static int (*next)(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);
  if (take_failure(&thread_failures)) {
    return EAGAIN;
  }
  if (!next) {
    next = (int (*)(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *))dlsym(
        RTLD_NEXT, "pthread_create");
  }
  return next(thread, attr, start, arg);
}
