// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tier-3 EndpointSecurity AUTH_EXEC observer — thin C shim.
//
// All es_message_t / es_event_exec_t struct access lives here (where the
// EndpointSecurity headers apply); the ALLOW/DENY policy is delegated to Rust
// via `ah_es_authorize_ffi`.

#ifndef AH_ES_SHIM_H
#define AH_ES_SHIM_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

// Implemented in Rust (crate ah-es-observer). Given the exec target path and its
// argv (NUL-terminated C strings), returns 1 to ALLOW the exec, 0 to DENY it.
// Mirrors `ah_es_observer::authorize`.
extern int ah_es_authorize_ffi(const char *path, size_t argc,
                               const char *const *argv);

// Create an ES client, subscribe to ES_EVENT_TYPE_AUTH_EXEC, and service auth
// requests by calling `ah_es_authorize_ffi` and responding ALLOW/DENY.
//
// Return value is the raw `es_new_client_result_t` (SUCCESS == 0). On SUCCESS
// this blocks forever in the dispatch run loop and never returns; on any
// es_new_client / es_subscribe failure it returns the non-zero result code so
// the caller can surface the distinct reason (not-privileged / not-entitled /
// not-permitted / ...). See `AhEsNewClientResult` on the Rust side.
int ah_es_observer_run(void);

#ifdef __cplusplus
}
#endif

#endif // AH_ES_SHIM_H
