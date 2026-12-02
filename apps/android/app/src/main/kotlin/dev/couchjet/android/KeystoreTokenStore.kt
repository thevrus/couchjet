package dev.couchjet.android

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import java.io.File
import java.io.FileOutputStream
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.security.UnrecoverableKeyException
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import uniffi.rp_ffi.PsnStoreException
import uniffi.rp_ffi.PsnTokenStore

/**
 * Where the PSN sign-in is kept on Android (rp-psn's Keychain is Apple only): one opaque blob,
 * AES-GCM encrypted with a key that lives in the Android keystore and never leaves it, written
 * under `noBackupFilesDir` so it stays on this device. The key asks for no unlock, so a stream
 * can use the sign-in whenever it starts.
 *
 * File layout: a version byte, the 12-byte IV, then the ciphertext with its 16-byte tag. A new
 * IV for every save. Nothing here logs, and errors carry no data.
 */
class KeystoreTokenStore(context: Context) : PsnTokenStore {
    private val file = File(context.noBackupFilesDir, "psn-sign-in")

    /** The calls come from Rust threads and sign-out; one at a time keeps save and clear from crossing. */
    private val lock = LOCK

    override fun load(): ByteArray? = synchronized(lock) {
        val bytes = try {
            if (!file.exists()) return null
            file.readBytes()
        } catch (e: Exception) {
            throw failed("couldn't read the saved sign-in")
        }
        if (bytes.size <= HEADER + TAG_BYTES || bytes[0] != VERSION) return dropped()
        val key = try {
            existingKey()
        } catch (e: UnrecoverableKeyException) {
            return dropped()
        } catch (e: Exception) {
            throw failed("the keystore isn't available")
        } ?: return dropped() // the key is gone (cleared app data, a restore): sign in again
        try {
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BYTES * 8, bytes, 1, IV_BYTES))
            cipher.doFinal(bytes, HEADER, bytes.size - HEADER)
        } catch (e: KeyPermanentlyInvalidatedException) {
            dropped()
        } catch (e: AEADBadTagException) {
            // Not this key's, or damaged: unreadable for good.
            dropped()
        } catch (e: GeneralSecurityException) {
            throw failed("couldn't unlock the saved sign-in")
        } catch (e: RuntimeException) {
            // The keystore's own failures (ProviderException) are unchecked.
            throw failed("couldn't unlock the saved sign-in")
        }
    }

    override fun save(blob: ByteArray) = synchronized(lock) {
        // A token refresh that was under way when the person signed out must not bring the
        // sign-in back.
        if (signedOut) throw failed("signed out")
        val sealed = try {
            seal(key(), blob)
        } catch (e: KeyPermanentlyInvalidatedException) {
            // A key that no longer works is replaced; the sign-in being saved is new anyway.
            deleteKey()
            try {
                seal(key(), blob)
            } catch (e: KeyPermanentlyInvalidatedException) {
                throw failed("the keystore refused a new key")
            }
        }
        try {
            file.parentFile?.mkdirs()
            val tmp = File(file.parentFile, file.name + ".tmp")
            FileOutputStream(tmp).use { out ->
                out.write(sealed)
                out.fd.sync()
            }
            if (!tmp.renameTo(file)) {
                tmp.delete()
                throw failed("couldn't save the sign-in")
            }
        } catch (e: PsnStoreException) {
            throw e
        } catch (e: Exception) {
            throw failed("couldn't save the sign-in")
        }
    }

    override fun clear() = synchronized(lock) {
        val gone = runCatching {
            File(file.parentFile, file.name + ".tmp").delete()
            !file.exists() || file.delete()
        }.getOrDefault(false)
        if (!gone) throw failed("couldn't remove the saved sign-in")
    }

    /** Signing out on this device: the sign-in is removed, and saves are refused until [reopen]. */
    fun forget() = synchronized(lock) {
        signedOut = true
        runCatching { clear() }
        Unit
    }

    /** Before a new sign-in: saves are taken again. */
    fun reopen() = synchronized(lock) {
        signedOut = false
    }

    /** Whether a sign-in is kept, without unlocking it. */
    fun isKept(): Boolean = runCatching { file.exists() }.getOrDefault(false)

    private fun seal(key: SecretKey, blob: ByteArray): ByteArray = try {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        // The keystore picks a random IV (randomized encryption is on by default).
        cipher.init(Cipher.ENCRYPT_MODE, key)
        val iv = cipher.iv
        if (iv.size != IV_BYTES) throw failed("the keystore gave an unexpected IV")
        byteArrayOf(VERSION) + iv + cipher.doFinal(blob)
    } catch (e: KeyPermanentlyInvalidatedException) {
        throw e
    } catch (e: PsnStoreException) {
        throw e
    } catch (e: Exception) {
        throw failed("couldn't lock the sign-in")
    }

    /** An unreadable blob is removed: the person signs in again. */
    private fun dropped(): ByteArray? {
        runCatching { file.delete() }
        return null
    }

    private fun keyStore(): KeyStore = KeyStore.getInstance(KEYSTORE).apply { load(null) }

    private fun existingKey(): SecretKey? = keyStore().getKey(ALIAS, null) as? SecretKey

    private fun key(): SecretKey = try {
        existingKey() ?: KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE).run {
            init(
                KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build(),
            )
            generateKey()
        }
    } catch (e: Exception) {
        throw failed("the keystore isn't available")
    }

    private fun deleteKey() {
        runCatching { keyStore().deleteEntry(ALIAS) }
    }

    private fun failed(reason: String) = PsnStoreException.Failed(reason)

    private companion object {
        val LOCK = Any()

        /** Set by [forget] for the life of the process, or until [reopen]. Guarded by [LOCK]. */
        @Volatile var signedOut = false
        const val KEYSTORE = "AndroidKeyStore"
        const val ALIAS = "couchjet.psn-sign-in"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
        const val VERSION: Byte = 1
        const val IV_BYTES = 12
        const val TAG_BYTES = 16
        const val HEADER = 1 + IV_BYTES
    }
}
