// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal.core

// Tests of where the endpoint key lives (specs/Voice-Apps.md § Pairing and
// signed requests, step 1). The platform's key store is a stand-in here: the
// sealer is the JCA's real AES-256-GCM with a key held in memory, as Android
// Keystore's would be held in its hardware, and the "key store" Ed25519 key is
// a JCA key the stand-in hands out.

import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

private class MemoryFiles : KeyFiles {
    val map = mutableMapOf<String, ByteArray>()

    override fun read(name: String) = map[name]?.copyOf()

    override fun write(name: String, bytes: ByteArray) {
        map[name] = bytes.copyOf()
    }
}

private class GcmSealer(private val key: SecretKey = KeyGenerator.getInstance("AES").apply { init(256) }.generateKey()) : Sealer {
    override fun seal(plain: ByteArray): ByteArray {
        val iv = ByteArray(12).also { SecureRandom().nextBytes(it) }
        val c = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, key, GCMParameterSpec(128, iv)) }
        return iv + c.doFinal(plain)
    }

    override fun open(sealed: ByteArray): ByteArray {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
            .apply { init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, sealed.copyOfRange(0, 12))) }
        return c.doFinal(sealed, 12, sealed.size - 12)
    }
}

/** A key store with ([hasEd25519]) or without Ed25519 keys. */
private class StandInStore(var hasEd25519: Boolean, val throws: Boolean = false) : PlatformKeys {
    var key: DeviceSigner? = null
    var created = 0

    override fun keyStoreSigner(create: Boolean): DeviceSigner? {
        if (throws) throw IllegalStateException("no such algorithm")
        if (!hasEd25519) return null
        if (key == null && create) {
            key = JcaDeviceSigner.generate()
            created++
        }
        return key
    }
}

class EndpointKeysTest {
    @Test
    fun `without Ed25519 in the key store the seed is sealed in a file, and the same key comes back`() {
        val files = MemoryFiles()
        val sealer = GcmSealer()
        val store = StandInStore(hasEd25519 = false)
        val first = EndpointKeys(files, sealer, store).load()
        assertEquals(KeyHome.SEALED_FILE, EndpointKeys(files, sealer, store).home())
        val sealed = files.map[EndpointKeys.SEED]!!
        assertEquals(12 + 32 + 16, sealed.size, "iv, seed, tag")
        val again = EndpointKeys(files, sealer, store).load()
        assertContentEquals(first.publicKey, again.publicKey)
        val msg = "hello".toByteArray()
        assertContentEquals(first.sign(msg), again.sign(msg), "Ed25519 is deterministic: the same seed")
        // The file alone is not the key: the seed is nowhere in it.
        assertFalse(sealed.toList().windowed(32).any { w -> JcaDeviceSigner.fromSeed(w.toByteArray()).publicKey.contentEquals(first.publicKey) })
    }

    @Test
    fun `with Ed25519 in the key store the key is made there and no file holds it`() {
        val files = MemoryFiles()
        val store = StandInStore(hasEd25519 = true)
        val first = EndpointKeys(files, GcmSealer(), store).load()
        assertEquals(KeyHome.KEY_STORE, EndpointKeys(files, GcmSealer(), store).home())
        assertNull(files.map[EndpointKeys.SEED])
        assertContentEquals(first.publicKey, EndpointKeys(files, GcmSealer(), store).load().publicKey)
        assertEquals(1, store.created)
    }

    @Test
    fun `a key store that throws on the first try counts as one without Ed25519`() {
        val files = MemoryFiles()
        EndpointKeys(files, GcmSealer(), StandInStore(hasEd25519 = true, throws = true)).load()
        assertEquals(KeyHome.SEALED_FILE, EndpointKeys(files, GcmSealer(), StandInStore(false)).home())
    }

    @Test
    fun `a lost key is reported, never replaced by a new one`() {
        val files = MemoryFiles()
        val store = StandInStore(hasEd25519 = true)
        EndpointKeys(files, GcmSealer(), store).load()
        store.key = null
        val e = assertFailsWith<KeyUnavailable> { EndpointKeys(files, GcmSealer(), store).load() }
        assertTrue("pair the terminal again" in e.reason)
        assertEquals(1, store.created, "no second key")

        val sealedFiles = MemoryFiles()
        val sealer = GcmSealer()
        EndpointKeys(sealedFiles, sealer, StandInStore(false)).load()
        val before = sealedFiles.map[EndpointKeys.SEED]!!.copyOf()
        // Another sealing key (the key store's was reset): the file no longer opens.
        assertFailsWith<KeyUnavailable> { EndpointKeys(sealedFiles, GcmSealer(), StandInStore(false)).load() }
        sealedFiles.map[EndpointKeys.SEED]!![20] = (before[20] + 1).toByte()
        assertFailsWith<KeyUnavailable> { EndpointKeys(sealedFiles, sealer, StandInStore(false)).load() }
        sealedFiles.map.remove(EndpointKeys.SEED)
        assertFailsWith<KeyUnavailable> { EndpointKeys(sealedFiles, sealer, StandInStore(false)).load() }
        assertEquals(KeyHome.SEALED_FILE, EndpointKeys(sealedFiles, sealer, StandInStore(false)).home(), "nothing rewritten")
    }

    @Test
    fun `a phone with no Ed25519 at all says so and records nothing`() {
        val files = MemoryFiles()
        val keys = EndpointKeys(files, GcmSealer(), StandInStore(false), fromSeed = { throw java.security.NoSuchAlgorithmException("Ed25519") })
        assertEquals("this phone has no Ed25519 to sign with", assertFailsWith<KeyUnavailable> { keys.load() }.reason)
        assertTrue(files.map.isEmpty())
    }

    @Test
    fun `a first start cut off before the home is written decides again`() {
        val files = MemoryFiles()
        val sealer = GcmSealer()
        files.write(EndpointKeys.SEED, sealer.seal(ByteArray(32) { 9 }))
        val signer = EndpointKeys(files, sealer, StandInStore(false)).load()
        assertFalse(signer.publicKey.contentEquals(JcaDeviceSigner.fromSeed(ByteArray(32) { 9 }).publicKey), "a fresh seed, not the leftover")
        assertContentEquals(signer.publicKey, EndpointKeys(files, sealer, StandInStore(false)).load().publicKey)
    }
}
