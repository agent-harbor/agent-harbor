// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// SDS21 deliverable 4: the hardened Electron fuse configuration, as a single
// source of truth shared by the build hook (build-resources/flip-fuses.cjs,
// invoked from afterPack.cjs) and the config check
// (tests/fuses.config.test.cjs).
//
// `specs/Sensitive-Store-Key-Custody.md` § Tier 1, "Client hardening":
//   "Electron (all platforms): fuses with RunAsNode and the Node inspector
//    off, and asar integrity validation on."
//
// Electron fuses flip bits in the Electron binary at package time so a signed
// build cannot be turned into a generic Node/inspector at runtime. See
// <https://www.electronjs.org/docs/latest/tutorial/fuses> and
// <https://github.com/electron/fuses>.
//
// The three the spec names, plus the two adjacent Node escape hatches that
// would otherwise reopen the same hole:
//
//   * RunAsNode = false              — ELECTRON_RUN_AS_NODE no longer turns the
//                                      binary into a bare Node runtime.
//   * EnableNodeCliInspectArguments  — --inspect / --inspect-brk and the Node
//       = false                        inspector are rejected.
//   * EnableNodeOptionsEnvironmentVariable = false
//                                    — NODE_OPTIONS (which can smuggle
//                                      --require / --inspect) is ignored.
//   * OnlyLoadAppFromAsar = true     — the app is loaded only from the sealed
//                                      app.asar, never an unpacked directory a
//                                      same-user attacker could tamper with.
//   * EnableEmbeddedAsarIntegrityValidation = true
//                                    — the asar's integrity hash is validated
//                                      on load (asar integrity ON).
//   * EnableCookieEncryption = true  — defence in depth for stored cookies.
//
// The keys are the string names of `@electron/fuses`'s `FuseV1Options` enum, so
// this file has no dependency of its own and the hook maps them onto the enum.

/** The fuse wire/schema version these values target (`@electron/fuses` V1). */
const FUSE_VERSION = '1';

/**
 * The hardened fuse values. `false` disables a capability; `true` enables a
 * protection. Keyed by `FuseV1Options` member name.
 */
const HARDENED_FUSES = Object.freeze({
  RunAsNode: false,
  EnableCookieEncryption: true,
  EnableNodeOptionsEnvironmentVariable: false,
  EnableNodeCliInspectArguments: false,
  EnableEmbeddedAsarIntegrityValidation: true,
  OnlyLoadAppFromAsar: true,
});

/**
 * The subset the SDS21 spec names explicitly, asserted by the config check and
 * the review so a future edit cannot silently weaken them.
 */
const SPEC_REQUIRED = Object.freeze({
  RunAsNode: false, // "RunAsNode ... off"
  EnableNodeCliInspectArguments: false, // "the Node inspector off"
  OnlyLoadAppFromAsar: true, // "asar integrity validation on"
  EnableEmbeddedAsarIntegrityValidation: true, // "asar integrity validation on"
});

module.exports = { FUSE_VERSION, HARDENED_FUSES, SPEC_REQUIRED };
