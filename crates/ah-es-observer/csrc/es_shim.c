// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tier-3 EndpointSecurity AUTH_EXEC observer — thin C shim (see es_shim.h).
//
// This is the ES client layer for `specs/Public/Static-Binary-Command-
// Interception.macOS.md` Tier 3. It creates an ES client, subscribes to
// ES_EVENT_TYPE_AUTH_EXEC, and for every attempted exec asks the Rust policy
// (`ah_es_authorize_ffi`, which drives `ah_cmdtrace_allowlist`'s
// AllowlistMatchConsume) whether to respond ES_AUTH_RESULT_ALLOW or _DENY.
//
// It links `libEndpointSecurity` and requires the
// `com.apple.developer.endpoint-security.client` entitlement embedded in the
// (ad-hoc, on a SIP-off host) signature, root, and Full Disk Access — see the
// crate docs and es_new_client() result handling.

#include "es_shim.h"

#include <EndpointSecurity/EndpointSecurity.h>
#include <dispatch/dispatch.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// Copy an es_string_token_t (a {data,length} pair that is NOT NUL-terminated)
// into a freshly malloc'd NUL-terminated C string. Returns NULL on OOM or a
// NULL token; caller frees.
static char *ah_es_dup_token(es_string_token_t tok) {
  if (tok.data == NULL) {
    return NULL;
  }
  char *out = (char *)malloc(tok.length + 1);
  if (out == NULL) {
    return NULL;
  }
  memcpy(out, tok.data, tok.length);
  out[tok.length] = '\0';
  return out;
}

// Handle one ES message. Only ES_EVENT_TYPE_AUTH_EXEC is subscribed; any other
// auth message is allowed defensively so a stray subscription can never wedge
// the machine.
static void ah_es_handle(es_client_t *client, const es_message_t *msg) {
  if (msg->event_type != ES_EVENT_TYPE_AUTH_EXEC) {
    if (msg->action_type == ES_ACTION_TYPE_AUTH) {
      es_respond_auth_result(client, msg, ES_AUTH_RESULT_ALLOW, false);
    }
    return;
  }

  const es_event_exec_t *exec = &msg->event.exec;

  // The exec target path: msg->event.exec.target->executable->path.
  char *path = ah_es_dup_token(exec->target->executable->path);

  uint32_t argc = es_exec_arg_count(exec);
  const char **argv = (const char **)calloc((size_t)argc + 1, sizeof(char *));
  if (argv != NULL) {
    for (uint32_t i = 0; i < argc; i++) {
      argv[i] = ah_es_dup_token(es_exec_arg(exec, i));
    }
  }

  // Delegate the ALLOW/DENY decision to the Rust allowlist seam. Fail-safe: if we
  // could not even render the path/argv, deny (an enabled observer must not pass
  // an exec it cannot describe).
  int allow = 0;
  if (path != NULL && argv != NULL) {
    allow = ah_es_authorize_ffi(path, (size_t)argc, argv);
  }

  es_respond_auth_result(client, msg,
                         allow ? ES_AUTH_RESULT_ALLOW : ES_AUTH_RESULT_DENY,
                         false);

  if (argv != NULL) {
    for (uint32_t i = 0; i < argc; i++) {
      free((void *)argv[i]);
    }
    free((void *)argv);
  }
  free(path);
}

int ah_es_observer_run(void) {
  es_client_t *client = NULL;
  es_new_client_result_t res = es_new_client(&client, ^(es_client_t *c,
                                                        const es_message_t *m) {
    ah_es_handle(c, m);
  });
  if (res != ES_NEW_CLIENT_RESULT_SUCCESS) {
    return (int)res;
  }

  es_event_type_t events[] = {ES_EVENT_TYPE_AUTH_EXEC};
  if (es_subscribe(client, events, 1) != ES_RETURN_SUCCESS) {
    es_delete_client(client);
    // Surface as a generic internal failure code (non-SUCCESS); subscribe
    // failing after a successful new_client is an ES-internal error.
    return (int)ES_NEW_CLIENT_RESULT_ERR_INTERNAL;
  }

  // Service events forever. On a successful client this never returns.
  dispatch_main();
  return (int)ES_NEW_CLIENT_RESULT_SUCCESS;
}
