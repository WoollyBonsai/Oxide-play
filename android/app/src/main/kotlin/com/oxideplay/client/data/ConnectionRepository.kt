package com.oxideplay.client.data

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

class ConnectionRepository(context: Context) {
    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    private val json = Json {
        ignoreUnknownKeys = true
        encodeDefaults = true
    }

    fun loadProfiles(): List<ConnectionProfile> {
        val raw = prefs.getString(KEY_PROFILES, null) ?: return emptyList()
        return runCatching {
            json.decodeFromString<List<ConnectionProfile>>(raw).map { p ->
                p.copy(password = decryptPassword(p.id, p.password))
            }
        }.getOrDefault(emptyList())
    }

    fun getProfile(id: String): ConnectionProfile? = loadProfiles().firstOrNull { it.id == id }

    fun upsertProfile(profile: ConnectionProfile): List<ConnectionProfile> {
        val current = loadProfiles().toMutableList()
        val clean = profile.copy(
            name = profile.name.trim().ifEmpty { profile.host.trim() },
            host = profile.host.trim(),
            username = profile.username.trim(),
            port = profile.port.coerceIn(1, 65535),
        )
        val idx = current.indexOfFirst { it.id == clean.id }
        if (idx >= 0) current[idx] = clean else current.add(0, clean)
        persist(current)
        return current
    }

    fun deleteProfile(id: String): List<ConnectionProfile> {
        val updated = loadProfiles().filterNot { it.id == id }
        persist(updated)
        return updated
    }

    fun markConnected(id: String) {
        val updated = loadProfiles().map {
            if (it.id == id) it.copy(lastConnectedEpochMs = System.currentTimeMillis()) else it
        }
        persist(updated)
    }

    private fun persist(profiles: List<ConnectionProfile>) {
        val sealed = profiles.map { p ->
            p.copy(password = encryptPassword(p.id, p.password))
        }
        prefs.edit().putString(KEY_PROFILES, json.encodeToString(sealed)).apply()
    }

    private fun encryptPassword(profileId: String, plain: String): String {
        if (plain.isEmpty()) return ""
        return runCatching {
            val key = getOrCreateKey()
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, key)
            val iv = cipher.iv
            val encrypted = cipher.doFinal(plain.toByteArray(Charsets.UTF_8))
            val combined = ByteArray(iv.size + encrypted.size)
            System.arraycopy(iv, 0, combined, 0, iv.size)
            System.arraycopy(encrypted, 0, combined, iv.size, encrypted.size)
            ENC_PREFIX + Base64.encodeToString(combined, Base64.NO_WRAP)
        }.getOrElse {
            plain
        }
    }

    private fun decryptPassword(profileId: String, stored: String): String {
        if (!stored.startsWith(ENC_PREFIX)) return stored
        return runCatching {
            val payload = Base64.decode(stored.removePrefix(ENC_PREFIX), Base64.NO_WRAP)
            if (payload.size <= 12) return ""
            val iv = payload.copyOfRange(0, 12)
            val cipherText = payload.copyOfRange(12, payload.size)
            val key = getOrCreateKey()
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, iv))
            String(cipher.doFinal(cipherText), Charsets.UTF_8)
        }.getOrDefault("")
    }

    private fun getOrCreateKey(): SecretKey {
        val ks = KeyStore.getInstance(KEYSTORE_PROVIDER).apply { load(null) }
        (ks.getKey(KEY_ALIAS, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE_PROVIDER)
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        gen.init(spec)
        return gen.generateKey()
    }

    companion object {
        private const val PREFS_NAME = "oxide_profiles_v1"
        private const val KEY_PROFILES = "profiles_json"
        private const val KEYSTORE_PROVIDER = "AndroidKeyStore"
        private const val KEY_ALIAS = "oxide_profile_secret_key"
        private const val ENC_PREFIX = "enc1:"
    }
}
