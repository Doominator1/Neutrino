package dev.neutrino.client;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.util.Arrays;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** The hosts' passwords, encrypted with a key that never leaves the Android Keystore. */
final class Passwords {
    private static final String KEY = "passwords";
    private static final int IV = 12;

    private final SharedPreferences p;

    Passwords(Context c) { p = c.getSharedPreferences("passwords", Context.MODE_PRIVATE); }

    /** Null if there's none (or none that can still be read). */
    String get(HostAddress host) {
        String saved = p.getString(host.key(), null);
        if (saved == null) return null;
        try {
            byte[] b = Base64.decode(saved, Base64.NO_WRAP);
            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, b, 0, IV));
            c.updateAAD(host.key().getBytes(StandardCharsets.UTF_8));
            return new String(c.doFinal(b, IV, b.length - IV), StandardCharsets.UTF_8);
        } catch (Exception e) {
            return null;
        }
    }

    void save(HostAddress host, String password) {
        try {
            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.ENCRYPT_MODE, key());
            c.updateAAD(host.key().getBytes(StandardCharsets.UTF_8));
            byte[] sealed = c.doFinal(password.getBytes(StandardCharsets.UTF_8));
            byte[] b = Arrays.copyOf(c.getIV(), IV + sealed.length);
            System.arraycopy(sealed, 0, b, IV, sealed.length);
            p.edit().putString(host.key(), Base64.encodeToString(b, Base64.NO_WRAP)).apply();
        } catch (Exception e) {
            // Not saved: it's asked for again next time.
            remove(host);
        }
    }

    void remove(HostAddress host) { p.edit().remove(host.key()).apply(); }

    private static SecretKey key() throws GeneralSecurityException, java.io.IOException {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        SecretKey key = (SecretKey) store.getKey(KEY, null);
        if (key != null) return key;
        KeyGenerator g = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        g.init(new KeyGenParameterSpec.Builder(KEY, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return g.generateKey();
    }
}
