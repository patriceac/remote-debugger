package com.patrice.remotedebugger;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;

import org.bouncycastle.asn1.ASN1Integer;
import org.bouncycastle.asn1.ASN1OctetString;
import org.bouncycastle.asn1.ASN1Sequence;
import org.bouncycastle.asn1.DERSequence;
import org.json.JSONArray;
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
    private static final String RECEIVER_APPROVAL = "RemoteDebugger.ReceiverApproval.v1|";
    private static final String DELEGATION = "RemoteDebugger.MobileController.v2";
    private static final String LEGACY_DELEGATION = "RemoteDebugger.MobileController.v1";
    private static final String EXTENSION = "1.3.6.1.4.1.57264.45832.1";
    private static final String AUTHORITY = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEsl7SJeEx4X++vk1jndocVn8NaUgENs8ubXHassqM3Ji9aibaf7etWfDRuvZpWs/JaJ2D33Q8R/omWooWhxR8HA==";
    static final int MAX_ENROLLMENT = 8192;
    private static final Object ACCESS_LOCK = new Object();
    private final SharedPreferences encrypted;
    private List<PhoneComputers.Saved> routes = List.of();
    private List<SupportClient.Peer> roster = List.of();
    private boolean rosterCached;
    private Identity historyOwner;
    private String ownReceiver;

    record Relay(URI origin, String groupId, ReceiverIdentity device) {}

    record Identity(PrivateKey signingKey, X509Certificate certificate, JSONObject credential, Relay relay,
                    List<PhoneComputers.Saved> computers, long expires, String relayBinding) {
        boolean canControl() { return signingKey != null; }

        String sign(String nonce, String target, String operation, String binary) throws Exception {
            if (!canControl()) throw new UiError.Io(R.string.controller_not_approved);
            return signMessage(signingKey, "RemoteDebugger.UpdateAdmin.v1|" + nonce.toUpperCase(Locale.ROOT) + "|" +
                    target + "|" + operation + "|" + binary);
        }
    }

    record ReceiverIdentity(PrivateKey key, X509Certificate certificate) {
        String fingerprint() throws Exception { return Wire.hex(Wire.sha256(certificate.getEncoded())); }
        String sign(String message) throws Exception { return signMessage(key, message); }
    }

    private static String signMessage(PrivateKey key, String message) throws Exception {
        var signature = Signature.getInstance("SHA256withECDSA");
        signature.initSign(key);
        signature.update(Wire.utf8(message));
        return Wire.base64(rawSignature(signature.sign()));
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

    static boolean delegated(String controllerKey) { return !AUTHORITY.equals(controllerKey); }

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
        if (!isApprovedKey(key, BuildConfig.MOBILE_CONTROLLER_KEY_SHA256) || !validDelegation(key, credential, DELEGATION))
            throw new UiError.Io(R.string.controller_not_approved);
        return key;
    }

    static boolean isApprovedKey(String key, String fingerprint) throws Exception {
        if (key == null || key.length() != 124 || !Wire.hashValue(fingerprint)) return false;
        try { return Wire.hex(Wire.sha256(Wire.unbase64(key))).equalsIgnoreCase(fingerprint); }
        catch (IllegalArgumentException invalid) { return false; }
    }

    private static boolean current(long expires) {
        long now = Instant.now().getEpochSecond();
        return expires > now && expires <= now + 90 * 86400L + 300;
    }

    private static boolean validDelegation(String key, JSONObject credential, String format) throws Exception {
        long expires = credential.optLong("expiresUnix");
        String binding = credential.optString("relayBinding");
        return !key.isEmpty() && key.equals(credential.optString("publicKey")) && current(expires) &&
                (binding.isEmpty() || Wire.hashValue(binding)) &&
                verify(format + "|" + key + "|" + expires + "|" + binding, credential.optString("signature"));
    }

    PhoneAccess(Context context) { encrypted = context.getSharedPreferences("private-access", Context.MODE_PRIVATE); }

    byte[] request(String name) throws Exception {
        synchronized (ACCESS_LOCK) {
            KeyStore store = keys();
            ensureKey(store, SIGNING, KeyProperties.PURPOSE_SIGN);
            ensureKey(store, EXCHANGE, KeyProperties.PURPOSE_AGREE_KEY);
            return Wire.utf8(Wire.json("publicKey", publicKey(store, SIGNING), "encryptionKey", publicKey(store, EXCHANGE),
                    "fingerprint", receiverIdentity().fingerprint(), "name", name).toString());
        }
    }

    boolean canActivate() throws Exception {
        synchronized (ACCESS_LOCK) {
            var store = keys();
            return store.containsAlias(SIGNING) && store.containsAlias(EXCHANGE) &&
                    isApprovedKey(publicKey(store, SIGNING), BuildConfig.MOBILE_CONTROLLER_KEY_SHA256);
        }
    }

    Identity enroll(byte[] envelope) throws Exception {
        synchronized (ACCESS_LOCK) { return importAccess(envelope, false, null); }
    }

    Identity enrollReceiver(JSONObject envelope, URI expectedOrigin) throws Exception {
        synchronized (ACCESS_LOCK) { return importAccess(Wire.utf8(envelope.toString()), false, expectedOrigin); }
    }

    Identity activate(byte[] protectedSetup, char[] passphrase) throws Exception {
        byte[] envelope = ProtectedPhoneSetup.open(protectedSetup, passphrase);
        try {
            synchronized (ACCESS_LOCK) { return importAccess(envelope, true, null); }
        } finally { Arrays.fill(envelope, (byte) 0); }
    }

    private Identity importAccess(byte[] envelope, boolean activate, URI expectedOrigin) throws Exception {
        if (envelope.length > MAX_ENROLLMENT) throw new UiError.Io(R.string.access_file_too_large);
        var document = new JSONObject(new String(envelope, java.nio.charset.StandardCharsets.UTF_8));
        if (!ENROLLMENT.equals(document.optString("format"))) throw new UiError.Io(R.string.choose_access_file);
        String ephemeral = document.getString("ephemeralKey"), iv = document.getString("nonce"), ciphertext = document.getString("ciphertext");
        String signed = ENROLLMENT + "|" + ephemeral + "|" + iv + "|" + ciphertext;
        var mobile = document.optJSONObject("mobile");
        if (mobile != null) {
            if (activate || expectedOrigin == null) throw new UiError.Io(R.string.controller_not_approved);
            String binding = mobile.getString("relayBinding");
            String signer = verifiedNetworkDelegation(mobile.getString("publicKey"), mobile, binding);
            if (!verify(signer, RECEIVER_APPROVAL + binding + "|" + signed, document.getString("signature")))
                throw new UiError.Io(R.string.access_file_not_signed);
        } else if (!verify(signed, document.getString("signature")))
            throw new UiError.Io(R.string.access_file_not_signed);
        KeyStore store = keys();
        if (!store.containsAlias(SIGNING) || !store.containsAlias(EXCHANGE)) throw new UiError.Io(R.string.enrollment_request_required);
        byte[] context = enrollmentContext(publicKey(store, SIGNING), publicKey(store, EXCHANGE));
        byte[] key = enrollmentKey(KeyAgreement.getInstance("ECDH", PROVIDER),
                (PrivateKey) store.getKey(EXCHANGE, null), decodeKey(ephemeral), context);
        byte[] plaintext = null;
        try {
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            byte[] nonce = Wire.unbase64(iv);
            if (nonce.length != 12) throw new UiError.Io(R.string.invalid_phone_access_file);
            cipher.init(Cipher.DECRYPT_MODE, new SecretKeySpec(key, "AES"), new GCMParameterSpec(128, nonce));
            cipher.updateAAD(context);
            plaintext = cipher.doFinal(Wire.unbase64(ciphertext));
            var data = new JSONObject(new String(plaintext, java.nio.charset.StandardCharsets.UTF_8));
            if (expectedOrigin != null && !"receiver".equals(data.optString("role")))
                throw new UiError.Io(R.string.controller_not_approved);
            if (activate) migrateRelay(data);
            Identity verified = parseIdentity(data, store);
            if (expectedOrigin != null && (verified.relay() == null || !expectedOrigin.equals(verified.relay().origin().resolve("/"))))
                throw new UiError.Io(R.string.invalid_private_relay_settings);
            if (mobile != null && (!verified.relayBinding().equals(mobile.getString("relayBinding"))
                    || verified.expires() > mobile.getLong("expiresUnix")))
                throw new UiError.Io(R.string.controller_not_approved);
            if (verified.canControl() != activate) throw new UiError.Io(R.string.controller_not_approved);
            if (activate) saveAccess(Wire.utf8(data.toString()));
            else saveReceiver(data, verified, store);
            return verified;
        } finally {
            Arrays.fill(key, (byte) 0);
            if (plaintext != null) Arrays.fill(plaintext, (byte) 0);
        }
    }

    private static byte[] enrollmentContext(String signing, String exchange) {
        return Wire.utf8(ENROLLMENT + "|" + signing + "|" + exchange);
    }

    private static byte[] enrollmentKey(KeyAgreement agreement, PrivateKey own, PublicKey peer, byte[] context) throws Exception {
        agreement.init(own);
        agreement.doPhase(peer, true);
        byte[] shared = agreement.generateSecret();
        try {
            var digest = MessageDigest.getInstance("SHA-256");
            digest.update(shared);
            return digest.digest(context);
        } finally { Arrays.fill(shared, (byte) 0); }
    }

    // A pinned mobile controller may issue only a receiver grant for its own network.
    // No Windows authority key, controller certificate or saved computers are transferred.
    static JSONObject approveReceiver(Identity controller, String signing, String exchange) throws Exception {
        if (!controller.canControl() || controller.relay() == null || signing.equals(exchange))
            throw new UiError.Io(R.string.controller_not_approved);
        var relay = controller.relay();
        var binding = relay.groupId();
        var delegation = controller.credential();
        verifiedNetworkDelegation(Wire.base64(controller.certificate().getPublicKey().getEncoded()), delegation, binding);
        decodeKey(signing);
        var recipient = decodeKey(exchange);
        var generator = KeyPairGenerator.getInstance("EC");
        generator.initialize(new ECGenParameterSpec("secp256r1"));
        var pair = generator.generateKeyPair();
        byte[] context = enrollmentContext(signing, exchange);
        byte[] key = enrollmentKey(KeyAgreement.getInstance("ECDH"), pair.getPrivate(), recipient, context);
        byte[] plain = Wire.utf8(Wire.json("role", "receiver", "expiresUnix", controller.expires(),
                "relayBinding", binding, "internet", Wire.json("relayUrl", relay.origin().toString(),
                        "groupId", binding)).toString());
        try {
            var cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.ENCRYPT_MODE, new SecretKeySpec(key, "AES"));
            cipher.updateAAD(context);
            String ephemeral = Wire.base64(pair.getPublic().getEncoded());
            String iv = Wire.base64(cipher.getIV()), ciphertext = Wire.base64(cipher.doFinal(plain));
            String signature = signMessage(controller.signingKey(),
                    RECEIVER_APPROVAL + binding + "|" + ENROLLMENT + "|" + ephemeral + "|" + iv + "|" + ciphertext);
            return Wire.json("format", ENROLLMENT, "ephemeralKey", ephemeral, "nonce", iv, "ciphertext", ciphertext,
                    "signature", signature, "mobile", delegation);
        } finally {
            Arrays.fill(key, (byte) 0);
            Arrays.fill(plain, (byte) 0);
        }
    }

    Identity load() throws Exception {
        synchronized (ACCESS_LOCK) {
            byte[] encoded = read("access");
            if (encoded == null) return null;
            try {
                var store = keys();
                var data = new JSONObject(new String(encoded, java.nio.charset.StandardCharsets.UTF_8));
                boolean receiver = "receiver".equals(data.optString("role"));
                boolean migrated = migrateRelay(data);
                if (receiver) retireSigningKey(store, data.optString("retiredKey"));
                Identity identity = parseIdentity(data, store);
                if (!receiver && !identity.canControl()) saveReceiver(data, identity, store);
                else if (migrated) saveAccess(Wire.utf8(data.toString()));
                return identity;
            } finally { Arrays.fill(encoded, (byte) 0); }
        }
    }

    private Identity parseIdentity(JSONObject data, KeyStore store) throws Exception {
        if ("receiver".equals(data.optString("role"))) {
            long expires = data.getLong("expiresUnix");
            if (!current(expires)) throw new UiError.Io(R.string.phone_authorization_invalid);
            String binding = data.getString("relayBinding");
            return new Identity(null, null, null, relay(data, binding), List.of(), expires, binding);
        }
        var cert = (X509Certificate) CertificateFactory.getInstance("X.509").generateCertificate(
                new ByteArrayInputStream(Wire.unbase64(data.getString("certificate"))));
        cert.checkValidity();
        var authority = decodeKey(AUTHORITY);
        cert.verify(authority);
        String publicKey = publicKey(store, SIGNING);
        if (!publicKey.equals(Wire.base64(cert.getPublicKey().getEncoded()))) throw new UiError.Io(R.string.access_for_other_phone);
        byte[] extension = ASN1OctetString.getInstance(cert.getExtensionValue(EXTENSION)).getOctets();
        byte[] signed = ASN1OctetString.getInstance(extension).getOctets();
        var credential = new JSONObject(new String(signed, java.nio.charset.StandardCharsets.UTF_8));
        String binding = credential.getString("relayBinding");
        boolean modern = validDelegation(publicKey, credential, DELEGATION);
        if (!modern && !validDelegation(publicKey, credential, LEGACY_DELEGATION))
            throw new UiError.Io(R.string.phone_authorization_invalid);
        long expires = credential.getLong("expiresUnix");
        Relay relay = relay(data, binding);
        if (!modern || !isApprovedKey(publicKey, BuildConfig.MOBILE_CONTROLLER_KEY_SHA256))
            return new Identity(null, null, null, relay, List.of(), expires, binding);
        return new Identity((PrivateKey) store.getKey(SIGNING, null), cert, credential, relay,
                PhoneComputers.read(data.optJSONArray("computers")), expires, binding);
    }

    // Only installed profiles and authority-signed controller setup can migrate. Old session tokens are retired on save.
    static boolean migrateRelay(JSONObject data) throws Exception {
        var settings = data.optJSONObject("internet");
        if (settings == null || !settings.has("accessKey") && !settings.has("pairingKey")) return false;
        String old = settings.optString("accessKey");
        if (!Wire.hashValue(old) || !Wire.hashValue(settings.optString("pairingKey")))
            throw new UiError.Io(R.string.invalid_private_relay_settings);
        data.put("internet", Wire.json("relayUrl", settings.getString("relayUrl"),
                "groupId", Wire.hash(old.toUpperCase(Locale.ROOT))));
        return true;
    }

    private static Relay relay(JSONObject data, String binding) throws Exception {
        Relay relay = null;
        JSONObject settings = data.optJSONObject("internet");
        if (settings != null) {
            URI origin = URI.create(settings.getString("relayUrl"));
            if (!"https".equals(origin.getScheme()) || origin.getHost() == null || origin.getRawUserInfo() != null ||
                    origin.getRawQuery() != null || origin.getRawFragment() != null ||
                    (!origin.getRawPath().isEmpty() && !"/".equals(origin.getRawPath())) ||
                    settings.length() != 2 || !binding.matches("[A-F0-9]{64}") || !binding.equals(settings.optString("groupId")))
                throw new UiError.Io(R.string.invalid_private_relay_settings);
            relay = new Relay(origin, binding, receiverIdentity());
        } else if (!binding.isEmpty()) throw new UiError.Io(R.string.missing_private_relay_settings);
        return relay;
    }

    private void saveReceiver(JSONObject data, Identity identity, KeyStore store) throws Exception {
        String oldKey = store.containsAlias(SIGNING) ? publicKey(store, SIGNING) : "";
        String retiredKey = isApprovedKey(oldKey, BuildConfig.MOBILE_CONTROLLER_KEY_SHA256) ? "" : oldKey;
        byte[] record = Wire.utf8(Wire.json("role", "receiver", "expiresUnix", identity.expires(),
                "relayBinding", identity.relayBinding(), "internet", data.optJSONObject("internet"),
                "retiredKey", retiredKey).toString());
        try { saveAccess(record); } finally { Arrays.fill(record, (byte) 0); }
        retireSigningKey(store, retiredKey);
    }

    private static void retireSigningKey(KeyStore store, String retiredKey) throws Exception {
        if (!retiredKey.isEmpty() && store.containsAlias(SIGNING) && retiredKey.equals(publicKey(store, SIGNING)) &&
                !isApprovedKey(retiredKey, BuildConfig.MOBILE_CONTROLLER_KEY_SHA256)) store.deleteEntry(SIGNING);
    }

    private synchronized void saveAccess(byte[] data) throws Exception {
        if (!encrypted.edit().putString("access", encrypt("access", data)).remove("session").commit())
            throw new UiError.Io(R.string.save_phone_access_failed);
        clearHistory();
    }

    synchronized void clearHistory() {
        historyOwner = null;
        routes = List.of();
        roster = List.of();
        rosterCached = false;
    }

    boolean enrolled() { return encrypted.contains("access"); }

    void requireAccess(Identity identity, boolean mobile, String peer) throws Exception {
        requireAccess(identity, mobile, peer, null, null);
    }

    void requireAccess(Identity identity, boolean mobile, String peer, String controller, String discovery) throws Exception {
        if (identity.relay() == null) return;
        String enrollment = encrypted.getString("access", null);
        if (enrollment == null) throw new DeviceAccess.Denied(true, false);
        try {
            DeviceAccess.require(identity, null, mobile, controller, discovery);
            if (peer != null) DeviceAccess.require(identity, peer, mobile, null, null);
        } catch (DeviceAccess.Denied denied) {
            if (denied.own) synchronized (ACCESS_LOCK) {
                // A late response for the old grant must never invalidate a fresh enrollment.
                if (enrollment.equals(encrypted.getString("access", null))) {
                    encrypted.edit().remove("access").remove("session").remove("roster-" + identity.relayBinding())
                            .remove("paired-" + identity.relayBinding()).commit();
                }
            }
            throw denied;
        }
        if (!enrollment.equals(encrypted.getString("access", null))) throw new DeviceAccess.Denied(false, false);
    }

    synchronized List<PhoneComputers.Item> computers(Identity identity, List<SupportClient.Peer> live) {
        if (historyOwner != identity) return List.of();
        return PhoneComputers.merge(routes, live, identity.relay() == null ? null : roster);
    }

    synchronized boolean mayRestore(Identity identity, String fingerprint) {
        // An upgrade can restore an active session before the first roster response arrives.
        return historyOwner == identity && (identity.relay() == null || !rosterCached ||
                roster.stream().anyMatch(peer -> peer.fingerprint().equals(fingerprint)));
    }

    synchronized void loadComputers(Identity identity, String self) {
        historyOwner = identity;
        ownReceiver = self;
        List<PhoneComputers.Saved> paired = List.of();
        try {
            byte[] data = read("paired-" + identity.relayBinding());
            if (data != null) paired = PhoneComputers.read(new JSONArray(new String(data, java.nio.charset.StandardCharsets.UTF_8)));
        } catch (Exception ignored) { /* An unreadable local list must not block enrollment. */ }
        // Old enrollment and pairing snapshots supply connection settings only, never relay membership.
        routes = PhoneComputers.restore(identity.computers(), paired, self);
        roster = List.of();
        rosterCached = false;
        try {
            byte[] data = read("roster-" + identity.relayBinding());
            if (data != null) roster = PhoneComputers.rosterResponse(
                    new JSONObject(new String(data, java.nio.charset.StandardCharsets.UTF_8)), self);
            rosterCached = data != null;
        } catch (Exception ignored) { /* Wait for the next confirmed roster. */ }
    }

    synchronized boolean confirmRoster(Identity identity, JSONObject response, String removed) throws Exception {
        if (identity != historyOwner || !enrolled()) throw new UiError.Io(R.string.controller_not_approved);
        var confirmed = PhoneComputers.rosterResponse(response, ownReceiver);
        if (confirmed.stream().anyMatch(peer -> peer.fingerprint().equals(removed)))
            throw new UiError.Io(R.string.invalid_relay_device_list);
        if (rosterCached && roster.equals(confirmed)) return false;
        String key = "roster-" + identity.relayBinding();
        roster = confirmed;
        rosterCached = false;
        try {
            if (!encrypted.edit().putString(key, encrypt(key, Wire.utf8(response.toString()))).commit())
                throw new UiError.Io(R.string.save_phone_access_failed);
            rosterCached = true;
        } catch (Exception error) {
            encrypted.edit().remove(key).commit();
            throw error;
        }
        return true;
    }

    private SharedPreferences.Editor writeComputers(SharedPreferences.Editor changes, Identity identity,
                                                    List<PhoneComputers.Saved> saved) throws Exception {
        String key = "paired-" + identity.relayBinding();
        return changes.putString(key, encrypt(key, Wire.utf8(PhoneComputers.store(saved).toString())));
    }

    synchronized void saveSession(Identity identity, SupportClient.Session session) throws Exception {
        if (identity != historyOwner || !enrolled() || session.peer().fingerprint().equalsIgnoreCase(ownReceiver))
            throw new UiError.Io(R.string.remote_identity_unverified);
        var changes = encrypted.edit().putString("session", encrypt("session", Wire.utf8(session.saved().toString())));
        var saved = PhoneComputers.remember(routes, session.peer());
        if (saved != routes) writeComputers(changes, identity, saved);
        if (!changes.commit()) throw new UiError.Io(R.string.save_phone_access_failed);
        routes = saved;
    }

    private String encrypt(String name, byte[] data) throws Exception {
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
        return Wire.base64(cipher.getIV()) + "." + Wire.base64(cipher.doFinal(data));
    }

    synchronized byte[] read(String name) throws Exception {
        String value = encrypted.getString(name, null);
        if (value == null) return null;
        String[] parts = value.split("\\.", -1);
        if (parts.length != 2) throw new UiError.Io(R.string.invalid_saved_phone_access);
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.DECRYPT_MODE, keys().getKey(STORAGE, null), new GCMParameterSpec(128, Wire.unbase64(parts[0])));
        cipher.updateAAD(Wire.utf8(name));
        return cipher.doFinal(Wire.unbase64(parts[1]));
    }

    synchronized void clearSession() { encrypted.edit().remove("session").apply(); }

    void forget() throws Exception {
        synchronized (ACCESS_LOCK) {
            synchronized (this) {
                if (!encrypted.edit().clear().commit()) throw new UiError.Io(R.string.clear_phone_access_failed);
                clearHistory();
            }
            KeyStore store = keys();
            for (String alias : new String[]{SIGNING, EXCHANGE, STORAGE}) store.deleteEntry(alias);
        }
    }

    private static PublicKey decodeKey(String value) throws Exception {
        if (value.length() != 124) throw new UiError.Io(R.string.invalid_enrollment_key);
        return KeyFactory.getInstance("EC").generatePublic(new X509EncodedKeySpec(Wire.unbase64(value)));
    }

    private static KeyStore keys() throws Exception {
        KeyStore store = KeyStore.getInstance(PROVIDER);
        store.load(null);
        return store;
    }

    private static String publicKey(KeyStore keys, String alias) throws Exception {
        var certificate = keys.getCertificate(alias);
        if (certificate == null) throw new UiError.Io(R.string.enrollment_keys_missing);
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
