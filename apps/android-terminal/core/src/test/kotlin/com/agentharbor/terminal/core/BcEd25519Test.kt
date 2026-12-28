// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal.core

// Tests of the sealed-seed path's Ed25519 (Bouncy Castle's lightweight API):
// RFC 8032 § 7.1's vectors (TEST 1-3), and agreement with the JCA's Ed25519
// (JDK 17), which the pairing vectors already pin, on the public key a seed
// gives and on the signature.

import java.security.KeyFactory
import java.security.SecureRandom
import java.security.Signature
import java.security.spec.X509EncodedKeySpec
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

private fun unhex(s: String) = ByteArray(s.length / 2) { s.substring(it * 2, it * 2 + 2).toInt(16).toByte() }

/** RFC 8032 § 7.1: secret key, public key, message, signature. */
private val RFC8032 = listOf(
    listOf(
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        "",
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
    ),
    listOf(
        "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
        "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
        "72",
        "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
    ),
    listOf(
        "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
        "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
        "af82",
        "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
    ),
)

class BcEd25519Test {
    @Test
    fun `the RFC 8032 vectors`() {
        for ((sk, pk, msg, sig) in RFC8032) {
            val s = BcEd25519Signer.fromSeed(unhex(sk))
            assertContentEquals(unhex(pk), s.publicKey, pk)
            assertContentEquals(unhex(sig), s.sign(unhex(msg)), sig)
        }
    }

    @Test
    fun `a seed gives the JCA's public key and signature, and the JCA verifies it`() {
        val random = SecureRandom.getInstance("SHA1PRNG").apply { setSeed(20261224L) }
        val verifier = KeyFactory.getInstance("Ed25519")
        repeat(32) { i ->
            val seed = ByteArray(32).also { random.nextBytes(it) }
            val msg = ByteArray(i * 7).also { random.nextBytes(it) }
            val bc = BcEd25519Signer.fromSeed(seed)
            val jca = JcaDeviceSigner.fromSeed(seed)
            assertContentEquals(jca.publicKey, bc.publicKey, "seed $i")
            val sig = bc.sign(msg)
            assertContentEquals(jca.sign(msg), sig, "seed $i")
            val ok = Signature.getInstance("Ed25519").run {
                initVerify(verifier.generatePublic(X509EncodedKeySpec(JcaDeviceSigner.spki(bc.publicKey))))
                update(msg)
                verify(sig)
            }
            assertTrue(ok, "seed $i")
        }
    }

    @Test
    fun `the pairing reference seed gives the hub's reference key`() {
        // PairingTest's vector: seed [7] * 32, as the hub's test computes it.
        assertEquals("6kpsY-KcUgq-9VB7Ey7F-ZVHdq6-vnuSQh7qaRRG0iw", B64.encode(BcEd25519Signer.fromSeed(ByteArray(32) { 7 }).publicKey))
    }

    @Test
    fun `the signer keeps its own copy of the seed, and refuses a wrong length`() {
        val seed = unhex(RFC8032[0][0])
        val s = BcEd25519Signer.fromSeed(seed)
        seed.fill(0)
        assertContentEquals(unhex(RFC8032[0][1]), s.publicKey)
        assertContentEquals(unhex(RFC8032[0][3]), s.sign(ByteArray(0)))
        assertFailsWith<IllegalArgumentException> { BcEd25519Signer.fromSeed(ByteArray(31)) }
    }

    @Test
    fun `the sealed path signs with it by default`() {
        val files = object : KeyFiles {
            val map = mutableMapOf<String, ByteArray>()

            override fun read(name: String) = map[name]

            override fun write(name: String, bytes: ByteArray) {
                map[name] = bytes
            }
        }
        val identity = object : Sealer {
            override fun seal(plain: ByteArray) = plain.copyOf()

            override fun open(sealed: ByteArray) = sealed.copyOf()
        }
        val noStore = object : PlatformKeys {
            override fun keyStoreSigner(create: Boolean): DeviceSigner? = null
        }
        val signer = EndpointKeys(files, identity, noStore).load()
        assertTrue(signer is BcEd25519Signer, "${signer::class}")
    }
}
