// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Where the endpoint's Ed25519 key lives (specs/Voice-Apps.md § Pairing and
// signed requests, step 1; the sealed file was approved on 2026-12-27): in the
// platform's key store where that store holds Ed25519 keys, otherwise as a
// seed in an app-private file, sealed by a key the platform's key store holds.
// The first start decides, by trying the key store, and records the decision:
// a later start never makes a new key, because a new key is an unpaired
// endpoint.

package com.agentharbor.terminal.core

import java.security.SecureRandom

/** Where the endpoint key was put at first start. */
enum class KeyHome(val wire: String) {
    KEY_STORE("key-store"),
    SEALED_FILE("sealed-file"),
}

/** Seals and opens the seed with a key the platform's key store holds (on Android: AES-256-GCM). */
interface Sealer {
    fun seal(plain: ByteArray): ByteArray

    /** Throws when [sealed] was not sealed by this key or was changed. */
    fun open(sealed: ByteArray): ByteArray
}

/** Small app-private files; [write] replaces a file whole or not at all. */
interface KeyFiles {
    fun read(name: String): ByteArray?

    fun write(name: String, bytes: ByteArray)
}

/** The platform's key store, for an Ed25519 key of its own. */
interface PlatformKeys {
    /**
     * The key store's endpoint key: made first when [create] and it has none.
     * Null when the store holds no Ed25519 keys, or (without [create]) has no endpoint key.
     */
    fun keyStoreSigner(create: Boolean): DeviceSigner?
}

/** The endpoint key cannot be loaded or made; [reason] goes to Home and the log. */
class KeyUnavailable(val reason: String, cause: Throwable? = null) : Exception(reason, cause)

class EndpointKeys(
    private val files: KeyFiles,
    private val sealer: Sealer,
    private val platform: PlatformKeys,
    private val random: SecureRandom = SecureRandom(),
    /** A signer from a 32-byte seed: the sealed-file path's Ed25519, the same on every phone. */
    private val fromSeed: (ByteArray) -> DeviceSigner = BcEd25519Signer::fromSeed,
) {
    /** The endpoint's signer, making the key at first start. */
    fun load(): DeviceSigner {
        val home = files.read(HOME)?.toString(Charsets.UTF_8)
        return when (home) {
            null -> firstStart()
            KeyHome.KEY_STORE.wire -> platform.keyStoreSigner(create = false)
                ?: throw KeyUnavailable("the key store no longer holds the endpoint key: pair the terminal again")
            KeyHome.SEALED_FILE.wire -> fromSealedFile()
            else -> throw KeyUnavailable("unknown key home \"$home\"")
        }
    }

    /** Where the key is, once made; null before the first start. */
    fun home(): KeyHome? = files.read(HOME)?.toString(Charsets.UTF_8)?.let { h -> KeyHome.entries.firstOrNull { it.wire == h } }

    private fun firstStart(): DeviceSigner {
        // A key store that throws is one without Ed25519 keys, for this decision.
        val stored = runCatching { platform.keyStoreSigner(create = true) }.getOrNull()
        if (stored != null) {
            files.write(HOME, KeyHome.KEY_STORE.wire.toByteArray())
            return stored
        }
        val seed = ByteArray(32).also { random.nextBytes(it) }
        try {
            val signer = signerOf(seed)
            // The seed first, then the home: a start cut off between the two
            // finds no home and decides again, overwriting the unused seed.
            files.write(SEED, sealer.seal(seed))
            files.write(HOME, KeyHome.SEALED_FILE.wire.toByteArray())
            return signer
        } finally {
            seed.fill(0)
        }
    }

    private fun fromSealedFile(): DeviceSigner {
        val sealed = files.read(SEED) ?: throw KeyUnavailable("the endpoint key file is missing: pair the terminal again")
        val seed = try {
            sealer.open(sealed)
        } catch (e: Exception) {
            throw KeyUnavailable("the endpoint key file cannot be opened: pair the terminal again", e)
        }
        try {
            return signerOf(seed)
        } finally {
            seed.fill(0)
        }
    }

    private fun signerOf(seed: ByteArray): DeviceSigner = try {
        fromSeed(seed)
    } catch (e: Exception) {
        throw KeyUnavailable("this phone has no Ed25519 to sign with", e)
    }

    companion object {
        const val HOME = "endpoint-key-home"
        const val SEED = "endpoint-key.sealed"
    }
}
