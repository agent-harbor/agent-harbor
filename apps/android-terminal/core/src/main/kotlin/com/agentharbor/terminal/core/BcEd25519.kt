// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal.core

import org.bouncycastle.crypto.params.Ed25519PrivateKeyParameters
import org.bouncycastle.crypto.signers.Ed25519Signer

/**
 * Ed25519 from a 32-byte seed on Bouncy Castle's lightweight API: the signer
 * of a key kept as a sealed seed ([EndpointKeys]). It does not use the phone's
 * JCA providers, which hold Ed25519 only from Android 13, and it derives the
 * public key from the seed itself (RFC 8032 § 5.1.5), the same on every phone.
 * The dependency's version, hash and licence are in THIRD-PARTY.md.
 */
class BcEd25519Signer private constructor(private val key: Ed25519PrivateKeyParameters) : DeviceSigner {
    override val publicKey: ByteArray = key.generatePublicKey().encoded

    override fun sign(message: ByteArray): ByteArray {
        val s = Ed25519Signer()
        s.init(true, key)
        s.update(message, 0, message.size)
        return s.generateSignature()
    }

    companion object {
        /** The key's own copy of [seed] is held; the caller may wipe its array. */
        fun fromSeed(seed: ByteArray): BcEd25519Signer {
            require(seed.size == Ed25519PrivateKeyParameters.KEY_SIZE) { "an Ed25519 seed is 32 bytes" }
            return BcEd25519Signer(Ed25519PrivateKeyParameters(seed, 0))
        }
    }
}
