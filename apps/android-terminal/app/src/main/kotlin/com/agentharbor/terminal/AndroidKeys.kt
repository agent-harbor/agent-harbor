// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal

import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import com.agentharbor.terminal.core.DeviceSigner
import com.agentharbor.terminal.core.EndpointKeys
import com.agentharbor.terminal.core.KeyFiles
import com.agentharbor.terminal.core.PlatformKeys
import com.agentharbor.terminal.core.Sealer
import java.io.File
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.spec.ECGenParameterSpec
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * The endpoint key on Android (core's EndpointKeys decides where): an Ed25519
 * key in Android Keystore where it holds them (Android 13 and phones whose
 * key-store hardware has curve 25519), otherwise the seed sealed by a
 * Keystore AES-256-GCM key in a no-backup file of device-protected storage,
 * readable before the first unlock as the rest of the terminal's settings are.
 */
object AndroidKeys {
    private const val STORE = "AndroidKeyStore"
    private const val SIGN_ALIAS = "ahterm-endpoint-ed25519"
    private const val SEAL_ALIAS = "ahterm-endpoint-seal"

    fun endpointKeys(context: Context): EndpointKeys {
        val dir = File(context.createDeviceProtectedStorageContext().noBackupFilesDir, "endpoint-key")
        return EndpointKeys(Files(dir), KeystoreSealer(), KeystoreEd25519())
    }

    private fun keyStore(): KeyStore = KeyStore.getInstance(STORE).apply { load(null) }

    /** App-private files, each replaced whole through a rename. */
    private class Files(private val dir: File) : KeyFiles {
        override fun read(name: String): ByteArray? = File(dir, name).takeIf { it.isFile }?.readBytes()

        override fun write(name: String, bytes: ByteArray) {
            dir.mkdirs()
            val tmp = File(dir, "$name.tmp")
            tmp.outputStream().use { out ->
                out.write(bytes)
                out.fd.sync()
            }
            check(tmp.renameTo(File(dir, name))) { "could not replace $name" }
        }
    }

    /** AES-256-GCM under a Keystore key that never leaves it; the output is the IV, then the ciphertext and tag. */
    private class KeystoreSealer : Sealer {
        private fun key(): SecretKey {
            (keyStore().getKey(SEAL_ALIAS, null) as? SecretKey)?.let { return it }
            val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE)
            gen.init(
                KeyGenParameterSpec.Builder(SEAL_ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build(),
            )
            return gen.generateKey()
        }

        override fun seal(plain: ByteArray): ByteArray {
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.ENCRYPT_MODE, key())
            return c.iv + c.doFinal(plain)
        }

        override fun open(sealed: ByteArray): ByteArray {
            val key = keyStore().getKey(SEAL_ALIAS, null) as? SecretKey ?: error("the sealing key is gone")
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, sealed.copyOfRange(0, 12)))
            return c.doFinal(sealed, 12, sealed.size - 12)
        }
    }

    /** An Ed25519 key in Android Keystore, where it has them. */
    private class KeystoreEd25519 : PlatformKeys {
        override fun keyStoreSigner(create: Boolean): DeviceSigner? {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return null
            val ks = keyStore()
            if (!ks.containsAlias(SIGN_ALIAS)) {
                if (!create) return null
                val gen = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, STORE)
                gen.initialize(
                    KeyGenParameterSpec.Builder(SIGN_ALIAS, KeyProperties.PURPOSE_SIGN)
                        .setAlgorithmParameterSpec(ECGenParameterSpec("ed25519"))
                        .setDigests(KeyProperties.DIGEST_NONE)
                        .build(),
                )
                try {
                    gen.generateKeyPair()
                } catch (e: Exception) {
                    // This phone's key-store hardware has no curve 25519.
                    runCatching { ks.deleteEntry(SIGN_ALIAS) }
                    return null
                }
            }
            val signer = Signer(ks.getKey(SIGN_ALIAS, null) as PrivateKey, raw(ks.getCertificate(SIGN_ALIAS).publicKey.encoded))
            // The probe: a key that cannot sign a 64-byte Ed25519 signature is no key.
            if (create && signer.sign(ByteArray(1)).size != 64) {
                ks.deleteEntry(SIGN_ALIAS)
                return null
            }
            return signer
        }

        /** The raw 32 bytes of an X.509 Ed25519 public key (RFC 8410: a 12-byte prefix). */
        private fun raw(spki: ByteArray): ByteArray {
            check(spki.size == 44) { "unexpected Ed25519 public key encoding" }
            return spki.copyOfRange(12, 44)
        }

        private class Signer(private val key: PrivateKey, override val publicKey: ByteArray) : DeviceSigner {
            override fun sign(message: ByteArray): ByteArray = Signature.getInstance("Ed25519").run {
                initSign(key)
                update(message)
                sign()
            }
        }
    }
}
