package app.rustbox;

import android.content.Context;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.util.Arrays;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;
import org.json.JSONException;
import org.json.JSONObject;

/** What it takes to connect, encrypted with a key that can't leave this phone. */
final class Session {
    private static final String ALIAS = "session";
    private static final int IV = 12;

    private Session() {}

    private static File file(Context c) {
        return new File(c.getFilesDir(), "session");
    }

    static boolean exists(Context c) {
        return file(c).exists();
    }

    private static SecretKey key() throws GeneralSecurityException, IOException {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        SecretKey known = (SecretKey) store.getKey(ALIAS, null);
        if (known != null) {
            return known;
        }
        KeyGenerator maker = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        maker.init(new KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return maker.generateKey();
    }

    static JSONObject load(Context c) throws IOException {
        try {
            byte[] data = Files.readAllBytes(file(c).toPath());
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, data, 0, IV));
            return new JSONObject(new String(cipher.doFinal(data, IV, data.length - IV), StandardCharsets.UTF_8));
        } catch (GeneralSecurityException | JSONException | IllegalArgumentException e) {
            throw new IOException("this phone can no longer read its connection: unlink it in Settings and link it again", e);
        }
    }

    static void save(Context c, JSONObject session) throws IOException {
        try {
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.ENCRYPT_MODE, key());
            byte[] iv = cipher.getIV();
            byte[] data = cipher.doFinal(session.toString().getBytes(StandardCharsets.UTF_8));
            byte[] all = Arrays.copyOf(iv, iv.length + data.length);
            System.arraycopy(data, 0, all, iv.length, data.length);
            File temp = new File(c.getFilesDir(), "session.new");
            Files.write(temp.toPath(), all);
            Files.move(temp.toPath(), file(c).toPath(), StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE);
        } catch (GeneralSecurityException e) {
            throw new IOException("the connection couldn't be saved", e);
        }
    }

    static void forget(Context c) {
        file(c).delete();
        try {
            KeyStore store = KeyStore.getInstance("AndroidKeyStore");
            store.load(null);
            store.deleteEntry(ALIAS);
        } catch (GeneralSecurityException | IOException e) {
            // Without the file, the key opens nothing.
        }
    }
}
