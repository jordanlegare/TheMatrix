package org.thematrix.sdk

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.system.Os
import android.system.OsConstants
import java.io.DataInputStream
import java.io.File
import java.io.FileOutputStream
import java.nio.file.Files
import java.nio.file.LinkOption
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.thematrix.engine.Engine

// The engine lease excludes other processes. Serialize callers sharing a handle
// from alias lookup through verification, before the suspending Rust call.
private val profileLock = Any()

enum class ProfileProblem { MISSING_ENVELOPE, MISSING_KEY, INVALID_ENVELOPE }

class ProfileStorageException internal constructor(val problem: ProfileProblem) : Exception()

private const val STORE = "AndroidKeyStore"
private const val TRANSFORM = "AES/GCM/NoPadding"
private const val IV_SIZE = 12
private const val KEY_SIZE = 32
private const val TAG_SIZE = 16

/**
 * Call on the suspended Engine with the same no-backup directory passed to its
 * constructor. Only this storage adapter handles the transient profile secret.
 * A profile name must be stable, unique within this app and never reused.
 */
suspend fun Engine.unlockAndroidIdentity(context: Context, dataDir: File) = withContext(Dispatchers.IO) {
    val secret = synchronized(profileLock) { openProfile(context, dataDir) }
    try {
        check(secret.size == KEY_SIZE)
        unlockIdentity(secret)
    } finally {
        secret.fill(0)
    }
}

private fun openProfile(context: Context, dataDir: File): ByteArray {
    val root = context.noBackupFilesDir.canonicalFile
    require(dataDir.canonicalFile.parentFile == root && !Files.isSymbolicLink(dataDir.toPath()))
    val name = dataDir.name
    require(name.matches(Regex("[A-Za-z0-9_-]{1,80}")))
    val alias = "org.thematrix.identity.v1.$name"
    val envelope = File(dataDir, "android-profile-v1.bin")
    val store = KeyStore.getInstance(STORE).apply { load(null) }
    val fresh = Files.notExists(envelope.toPath(), LinkOption.NOFOLLOW_LINKS)
    if (fresh) {
        if (!Files.notExists(File(dataDir, "mobile-identity-v1.bin").toPath(), LinkOption.NOFOLLOW_LINKS)) {
            throw ProfileStorageException(ProfileProblem.MISSING_ENVELOPE)
        }
    }
    val wrappingKey = if (store.containsAlias(alias)) {
        store.getKey(alias, null) as? SecretKey
            ?: throw ProfileStorageException(ProfileProblem.MISSING_KEY)
    } else {
        if (!fresh) throw ProfileStorageException(ProfileProblem.MISSING_KEY)
        KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE).run {
            init(KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setRandomizedEncryptionRequired(true)
                .build())
            generateKey()
        }
    }
    val domain = alias.toByteArray(Charsets.UTF_8)
    if (fresh) publishEnvelope(envelope, wrappingKey, domain)

    // Retry the directory barrier after a power loss or failed initial sync.
    val dir = Os.open(dataDir.absolutePath, OsConstants.O_RDONLY, 0)
    try {
        Os.fsync(dir)
    } finally {
        Os.close(dir)
    }
    // Verify the installed envelope before Rust can migrate legacy files.
    if (!Files.isRegularFile(envelope.toPath(), LinkOption.NOFOLLOW_LINKS) ||
        envelope.length() != (IV_SIZE + KEY_SIZE + TAG_SIZE).toLong()
    ) throw ProfileStorageException(ProfileProblem.INVALID_ENVELOPE)
    val bytes = ByteArray(IV_SIZE + KEY_SIZE + TAG_SIZE)
    DataInputStream(envelope.inputStream()).use {
        it.readFully(bytes)
        check(it.read() == -1)
    }
    val cipher = Cipher.getInstance(TRANSFORM)
    cipher.init(Cipher.DECRYPT_MODE, wrappingKey, GCMParameterSpec(TAG_SIZE * 8, bytes, 0, IV_SIZE))
    cipher.updateAAD(domain)
    return cipher.doFinal(bytes, IV_SIZE, KEY_SIZE + TAG_SIZE)
}

private fun publishEnvelope(file: File, key: SecretKey, domain: ByteArray) {
    val cipher = Cipher.getInstance(TRANSFORM)
    cipher.init(Cipher.ENCRYPT_MODE, key)
    val iv = cipher.iv
    check(iv.size == IV_SIZE)
    cipher.updateAAD(domain)
    val secret = ByteArray(KEY_SIZE)
    val wrapped = try {
        SecureRandom().nextBytes(secret)
        cipher.doFinal(secret)
    } finally {
        secret.fill(0)
    }
    val parent = checkNotNull(file.parentFile)
    val temp = File.createTempFile("profile-", ".tmp", parent)
    try {
        FileOutputStream(temp).use {
            it.write(iv)
            it.write(wrapped)
            it.fd.sync()
        }
        // Android denies hard links for ordinary apps. Both files are siblings
        // under the profile lease and profileLock. Leave REPLACE_EXISTING and
        // ATOMIC_MOVE unset (ATOMIC_MOVE may replace an existing destination).
        Files.move(temp.toPath(), file.toPath())
    } finally {
        temp.delete()
    }
}
