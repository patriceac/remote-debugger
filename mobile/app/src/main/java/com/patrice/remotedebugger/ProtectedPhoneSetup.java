package com.patrice.remotedebugger;

import org.bouncycastle.crypto.generators.Argon2BytesGenerator;
import org.bouncycastle.crypto.params.Argon2Parameters;
import org.json.JSONObject;

import java.nio.charset.StandardCharsets;
import java.util.Arrays;

import javax.crypto.Cipher;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.SecretKeySpec;

final class ProtectedPhoneSetup {
    static final int MAX_BYTES = 16384;
    private static final String FORMAT = "RemoteDebugger.ProtectedSetup.v1";

    static boolean isProtected(byte[] file) throws Exception {
        return FORMAT.equals(new JSONObject(new String(file, StandardCharsets.UTF_8)).optString("format"));
    }

    static byte[] open(byte[] file, char[] passphrase) throws Exception {
        if (file.length > MAX_BYTES || passphrase.length == 0 || passphrase.length > 1024)
            throw new UiError.Io(R.string.activation_failed);
        byte[] key = new byte[32];
        Argon2Parameters parameters = null;
        try {
            var envelope = new JSONObject(new String(file, StandardCharsets.UTF_8));
            String profile = envelope.getString("profileId");
            if (!FORMAT.equals(envelope.getString("format")) || !profile.matches("[a-fA-F0-9]{32}"))
                throw new UiError.Io(R.string.activation_failed);
            byte[] salt = Wire.unbase64(envelope.getString("salt"));
            byte[] nonce = Wire.unbase64(envelope.getString("nonce"));
            byte[] ciphertext = Wire.unbase64(envelope.getString("ciphertext"));
            byte[] tag = Wire.unbase64(envelope.getString("tag"));
            if (salt.length != 16 || nonce.length != 12 || tag.length != 16 ||
                    ciphertext.length == 0 || ciphertext.length > PhoneAccess.MAX_ENROLLMENT)
                throw new UiError.Io(R.string.activation_failed);
            parameters = new Argon2Parameters.Builder(Argon2Parameters.ARGON2_id)
                    .withVersion(Argon2Parameters.ARGON2_VERSION_13).withSalt(salt)
                    .withMemoryAsKB(65536).withIterations(3).withParallelism(1).build();
            var generator = new Argon2BytesGenerator();
            generator.init(parameters);
            generator.generateBytes(passphrase, key);
            var cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.DECRYPT_MODE, new SecretKeySpec(key, "AES"), new GCMParameterSpec(128, nonce));
            cipher.updateAAD(Wire.utf8(FORMAT + "|" + profile));
            byte[] sealed = Arrays.copyOf(ciphertext, ciphertext.length + tag.length);
            System.arraycopy(tag, 0, sealed, ciphertext.length, tag.length);
            return cipher.doFinal(sealed);
        } catch (Exception error) {
            throw new UiError.Io(R.string.activation_failed, error);
        } finally {
            Arrays.fill(key, (byte) 0);
            if (parameters != null) parameters.clear();
        }
    }
}
