package com.patrice.remotedebugger;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;

import org.bouncycastle.asn1.ASN1Integer;
import org.bouncycastle.asn1.ASN1OctetString;
import org.bouncycastle.asn1.ASN1Sequence;
import org.bouncycastle.asn1.DERSequence;
import org.json.JSONObject;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.math.BigInteger;
import java.net.URI;
import java.security.KeyFactory;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.security.PrivateKey;
import java.security.PublicKey;
import java.security.Signature;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.security.spec.ECGenParameterSpec;
import java.security.spec.X509EncodedKeySpec;
import java.time.Instant;
import java.util.Arrays;
import java.util.List;
import java.util.Locale;

import javax.crypto.Cipher;
import javax.crypto.KeyAgreement;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.SecretKeySpec;

final class PhoneAccess {
    private static final String PROVIDER = "AndroidKeyStore";
    private static final String SIGNING = "remote-debugger-controller";
    private static final String EXCHANGE = "remote-debugger-enrollment";
    private static final String STORAGE = "remote-debugger-storage";
    private static final String RECEIVER = "remote-debugger-receiver";
    private static final String ENROLLMENT = "RemoteDebugger.MobileEnrollment.v1";
    private static final String DELEGATION = "RemoteDebugger.MobileController.v1";
    private static final String EXTENSION = "1.3.6.1.4.1.57264.45832.1";
    private static final String AUTHORITY = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEsl7SJeEx4X++vk1jndocVn8NaUgENs8ubXHassqM3Ji9aibaf7etWfDRuvZpWs/JaJ2D33Q8R/omWooWhxR8HA==";
    static final int MAX_ENROLLMENT = 8192;
    private final SharedPreferences encrypted;

    record Relay(URI origin, String accessKey, String pairingKey) {
        String secret(String invitation) throws Exception {
            byte[] key = Wire.unhex(pairingKey);
            try { return Wire.hex(Wire.hmac(key, Wire.utf8("RemoteDebugger.Private.v1|" + invitation))); }
            finally { Arrays.fill(key, (byte) 0); }
        }
    }

    record Identity(PrivateKey signingKey, X509Certificate certificate, JSONObject credential, Relay relay,
                    List<PhoneComputers.Saved> computers) {
        long expires() { return credential.optLong("expiresUnix"); }

        String sign(String nonce, String target, String operation, String binary) throws Exception {
            Signature signature = Signature.getInstance("SHA256withECDSA");
            signature.initSign(signingKey);
            signature.update(Wire.utf8("RemoteDebugger.UpdateAdmin.v1|" + nonce.toUpperCase(Locale.ROOT) + "|" +
                    target + "|" + operation + "|" + binary));
            return Wire.base64(rawSignature(signature.sign()));
        }
    }

    record ReceiverIdentity(PrivateKey key, X509Certificate certificate) {
        String fingerprint() throws Exception { return Wire.hex(Wire.sha256(certificate.getEncoded())); }
    }

    static synchronized ReceiverIdentity receiverIdentity() throws Exception {
        var store = keys();
        ensureKey(store, RECEIVER, KeyProperties.PURPOSE_SIGN);
        return new ReceiverIdentity((PrivateKey) store.getKey(RECEIVER, null), (X509Certificate) store.getCertificate(RECEIVER));
    }

    static String controllerKey(X509Certificate certificate, String relayBinding) throws Exception {
        certificate.checkValidity();
        String key = Wire.base64(certificate.getPublicKey().getEncoded());
        if (key.equals(AUTHORITY)) return key;
        certificate.verify(decodeKey(AUTHORITY));
        byte[] extension = certificate.getExtensionValue(EXTENSION);
        if (extension == null || extension.length > 1024) throw new IOException("Missing phone controller authorization.");
        var wrapped = ASN1OctetString.getInstance(extension).getOctets();
        var credential = new JSONObject(new String(ASN1OctetString.getInstance(wrapped).getOctets(), java.nio.charset.StandardCharsets.UTF_8));
        return verifiedNetworkDelegation(key, credential, relayBinding);
    }

    static boolean verifyControllerProof(JSONObject claim, String nonce, String target, String relayBinding) throws Exception {
        String binary = claim.optString("binary");
        if (!Wire.hashValue(binary) || !nonce.equals(claim.optString("nonce"))) return false;
        var delegation = claim.optJSONObject("mobile");
        String key = delegation == null ? AUTHORITY : verifiedNetworkDelegation(delegation.optString("publicKey"), delegation, relayBinding);
        return verify(key, "RemoteDebugger.UpdateAdmin.v1|" + nonce + "|" + target + "|support.discover|" + binary.toUpperCase(Locale.ROOT),
                claim.optString("proof"));
    }

    private static String verifiedNetworkDelegation(String key, JSONObject credential, String relayBinding) throws Exception {
        if (!relayBinding.equals(credential.optString("relayBinding")))
            throw new IOException("This phone is enrolled in a different private network.");
        return verifiedDelegation(key, credential);
    }

    private static String verifiedDelegation(String key, JSONObject credential) throws Exception {
        long expires = credential.optLong("expiresUnix"), now = Instant.now().getEpochSecond();
        String binding = credential.optString("relayBinding");
        if (key.isEmpty() || !key.equals(credential.optString("publicKey")) || expires <= now || expires > now + 90 * 86400L + 300 ||
                (!binding.isEmpty() && !Wire.hashValue(binding)) ||
                !verify(DELEGATION + "|" + key + "|" + expires + "|" + binding, credential.optString("signature")))
            throw new IOException("Phone controller authorization is invalid or expired.");
        return key;
    }

    PhoneAccess(Context context) { encrypted = context.getSharedPreferences("private-access", Context.MODE_PRIVATE); }

    synchronized byte[] request() throws Exception {
        KeyStore store = keys();
        ensureKey(store, SIGNING, KeyProperties.PURPOSE_SIGN);
        ensureKey(store, EXCHANGE, KeyProperties.PURPOSE_AGREE_KEY);
        return Wire.utf8(Wire.json("publicKey", publicKey(store, SIGNING), "encryptionKey", publicKey(store, EXCHANGE)).toString());
    }

    synchronized Identity enroll(byte[] envelope) throws Exception {
        if (envelope.length > MAX_ENROLLMENT) throw new IOException("The phone access file is too large.");
        var document = new JSONObject(new String(envelope, java.nio.charset.StandardCharsets.UTF_8));
        if (!ENROLLMENT.equals(document.optString("format"))) throw new IOException("Choose a Remote Debugger phone access file.");
        String ephemeral = document.getString("ephemeralKey"), iv = document.getString("nonce"), ciphertext = document.getString("ciphertext");
        if (!verify(ENROLLMENT + "|" + ephemeral + "|" + iv + "|" + ciphertext, document.getString("signature")))
            throw new IOException("This phone access file was not signed by your Windows controller.");
        KeyStore store = keys();
        if (!store.containsAlias(SIGNING) || !store.containsAlias(EXCHANGE)) throw new IOException("Create an enrollment request on this phone first.");
        byte[] context = Wire.utf8(ENROLLMENT + "|" + publicKey(store, SIGNING) + "|" + publicKey(store, EXCHANGE));
        KeyAgreement agreement = KeyAgreement.getInstance("ECDH", PROVIDER);
        agreement.init(store.getKey(EXCHANGE, null));
        agreement.doPhase(decodeKey(ephemeral), true);
        byte[] shared = agreement.generateSecret();
        var digest = MessageDigest.getInstance("SHA-256");
        digest.update(shared);
        byte[] key = digest.digest(context);
        Arrays.fill(shared, (byte) 0);
        byte[] plaintext = null;
        try {
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            byte[] nonce = Wire.unbase64(iv);
            if (nonce.length != 12) throw new IOException("Invalid phone access file.");
            cipher.init(Cipher.DECRYPT_MODE, new SecretKeySpec(key, "AES"), new GCMParameterSpec(128, nonce));
            cipher.updateAAD(context);
            plaintext = cipher.doFinal(Wire.unbase64(ciphertext));
            Identity verified = parseIdentity(plaintext, store);
            save("access", plaintext);
            return verified;
        } finally {
            Arrays.fill(key, (byte) 0);
            if (plaintext != null) Arrays.fill(plaintext, (byte) 0);
        }
    }

    synchronized Identity load() throws Exception {
        byte[] data = read("access");
        if (data == null) return null;
        try { return parseIdentity(data, keys()); }
        finally { Arrays.fill(data, (byte) 0); }
    }

    private Identity parseIdentity(byte[] plaintext, KeyStore store) throws Exception {
        var data = new JSONObject(new String(plaintext, java.nio.charset.StandardCharsets.UTF_8));
        var cert = (X509Certificate) CertificateFactory.getInstance("X.509").generateCertificate(
                new ByteArrayInputStream(Wire.unbase64(data.getString("certificate"))));
        cert.checkValidity();
        var authority = decodeKey(AUTHORITY);
        cert.verify(authority);
        String publicKey = publicKey(store, SIGNING);
        if (!publicKey.equals(Wire.base64(cert.getPublicKey().getEncoded()))) throw new IOException("This access file belongs to another phone.");
        byte[] extension = ASN1OctetString.getInstance(cert.getExtensionValue(EXTENSION)).getOctets();
        byte[] signed = ASN1OctetString.getInstance(extension).getOctets();
        var credential = new JSONObject(new String(signed, java.nio.charset.StandardCharsets.UTF_8));
        String binding = credential.getString("relayBinding");
        verifiedDelegation(publicKey, credential);
        Relay relay = null;
        JSONObject settings = data.optJSONObject("internet");
        if (settings != null) {
            URI origin = URI.create(settings.getString("relayUrl"));
            String access = settings.getString("accessKey"), pairing = settings.getString("pairingKey");
            if (!"https".equals(origin.getScheme()) || origin.getHost() == null || origin.getRawUserInfo() != null ||
                    origin.getRawQuery() != null || origin.getRawFragment() != null ||
                    (!origin.getRawPath().isEmpty() && !"/".equals(origin.getRawPath())) ||
                    !Wire.hashValue(access) || !Wire.hashValue(pairing) || !binding.equals(Wire.hash(access.toUpperCase(Locale.ROOT))))
                throw new IOException("Invalid private relay settings.");
            relay = new Relay(origin, access, pairing);
        } else if (!binding.isEmpty()) throw new IOException("The phone access file is missing its private relay settings.");
        return new Identity((PrivateKey) store.getKey(SIGNING, null), cert, credential, relay, PhoneComputers.read(data.optJSONArray("computers")));
    }

    synchronized void save(String name, byte[] data) throws Exception {
        KeyStore keys = keys();
        if (!keys.containsAlias(STORAGE)) {
            var generator = KeyGenerator.getInstance("AES", PROVIDER);
            generator.init(new KeyGenParameterSpec.Builder(STORAGE, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256).setBlockModes("GCM").setEncryptionPaddings("NoPadding").build());
            generator.generateKey();
        }
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.ENCRYPT_MODE, (SecretKey) keys.getKey(STORAGE, null));
        cipher.updateAAD(Wire.utf8(name));
        if (!encrypted.edit().putString(name, Wire.base64(cipher.getIV()) + "." + Wire.base64(cipher.doFinal(data))).commit())
            throw new IOException("Could not save phone access.");
    }

    synchronized byte[] read(String name) throws Exception {
        String value = encrypted.getString(name, null);
        if (value == null) return null;
        String[] parts = value.split("\\.", -1);
        if (parts.length != 2) throw new IOException("Invalid saved phone access.");
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.DECRYPT_MODE, keys().getKey(STORAGE, null), new GCMParameterSpec(128, Wire.unbase64(parts[0])));
        cipher.updateAAD(Wire.utf8(name));
        return cipher.doFinal(Wire.unbase64(parts[1]));
    }

    synchronized void clearSession() { encrypted.edit().remove("session").apply(); }

    synchronized void forget() throws Exception {
        if (!encrypted.edit().clear().commit()) throw new IOException("Could not clear phone access.");
        KeyStore store = keys();
        for (String alias : new String[]{SIGNING, EXCHANGE, STORAGE}) store.deleteEntry(alias);
    }

    private static PublicKey decodeKey(String value) throws Exception {
        if (value.length() != 124) throw new IOException("Invalid enrollment key.");
        return KeyFactory.getInstance("EC").generatePublic(new X509EncodedKeySpec(Wire.unbase64(value)));
    }

    private static KeyStore keys() throws Exception {
        KeyStore store = KeyStore.getInstance(PROVIDER);
        store.load(null);
        return store;
    }

    private static String publicKey(KeyStore keys, String alias) throws Exception {
        var certificate = keys.getCertificate(alias);
        if (certificate == null) throw new IOException("The phone enrollment keys are missing.");
        return Wire.base64(certificate.getPublicKey().getEncoded());
    }

    private static void ensureKey(KeyStore keys, String alias, int purpose) throws Exception {
        if (keys.containsAlias(alias)) return;
        var generator = KeyPairGenerator.getInstance("EC", PROVIDER);
        var spec = new KeyGenParameterSpec.Builder(alias, purpose)
                .setAlgorithmParameterSpec(new ECGenParameterSpec("secp256r1"));
        if (purpose == KeyProperties.PURPOSE_SIGN) {
            // Conscrypt passes a prehashed TLS transcript to opaque EC keys.
            spec.setDigests(KeyProperties.DIGEST_SHA256, KeyProperties.DIGEST_NONE);
        }
        generator.initialize(spec.build());
        generator.generateKeyPair();
    }

    private static byte[] rawSignature(byte[] der) {
        ASN1Sequence sequence = ASN1Sequence.getInstance(der);
        byte[] result = new byte[64];
        for (int i = 0; i < 2; i++) {
            BigInteger n = ASN1Integer.getInstance(sequence.getObjectAt(i)).getValue();
            if (n.signum() <= 0 || n.bitLength() > 256) throw new IllegalArgumentException("Invalid ECDSA signature.");
            byte[] value = n.toByteArray();
            int count = Math.min(value.length, 32);
            System.arraycopy(value, value.length - count, result, (i + 1) * 32 - count, count);
        }
        return result;
    }

    private static boolean verify(String message, String signature) throws Exception {
        return verify(AUTHORITY, message, signature);
    }

    private static boolean verify(String key, String message, String signature) throws Exception {
        byte[] raw = Wire.unbase64(signature);
        if (raw.length != 64) return false;
        var r = new ASN1Integer(new BigInteger(1, raw, 0, 32));
        var s = new ASN1Integer(new BigInteger(1, raw, 32, 32));
        var verifier = Signature.getInstance("SHA256withECDSA");
        verifier.initVerify(decodeKey(key));
        verifier.update(Wire.utf8(message));
        return verifier.verify(new DERSequence(new ASN1Integer[]{r, s}).getEncoded());
    }
}
