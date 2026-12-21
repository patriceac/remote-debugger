package com.patrice.remotedebugger;

import org.junit.Test;

import java.math.BigInteger;
import java.net.URI;
import java.security.KeyPairGenerator;
import java.security.Signature;
import java.security.spec.ECGenParameterSpec;
import java.util.Date;
import java.util.List;

import javax.security.auth.x500.X500Principal;

import static org.junit.Assert.*;

public class MobileActivationTest {
    @Test public void existingPrivateProfileMigratesOnceAndRetainsOnlyPublicGroupSettings() throws Exception {
        var old = Wire.json("internet", Wire.json("relayUrl", "https://relay.example/",
                "accessKey", "ab".repeat(32), "pairingKey", "CD".repeat(32)));
        assertTrue(PhoneAccess.migrateRelay(old));
        var settings = old.getJSONObject("internet");
        assertEquals(2, settings.length());
        assertEquals("https://relay.example/", settings.getString("relayUrl"));
        assertEquals(Wire.hash("AB".repeat(32)), settings.getString("groupId"));
        assertFalse(PhoneAccess.migrateRelay(old));
        assertThrows(UiError.Io.class, () -> PhoneAccess.migrateRelay(Wire.json("internet",
                Wire.json("relayUrl", "https://relay.example/", "accessKey", "AB".repeat(32)))));
    }

    @Test public void receiverSignsExactPostAndWebsocketTranscriptsWithoutBearer() throws Exception {
        var generator = KeyPairGenerator.getInstance("EC");
        generator.initialize(new ECGenParameterSpec("secp256r1"));
        var pair = generator.generateKeyPair();
        var cert = new org.bouncycastle.x509.X509V3CertificateGenerator();
        var name = new X500Principal("CN=Fixture");
        cert.setIssuerDN(name);
        cert.setSubjectDN(name);
        cert.setSerialNumber(BigInteger.ONE);
        cert.setNotBefore(new Date(0));
        cert.setNotAfter(new Date(2_000_000_000_000L));
        cert.setPublicKey(pair.getPublic());
        cert.setSignatureAlgorithm("SHA256withECDSA");
        var device = new PhoneAccess.ReceiverIdentity(pair.getPrivate(), cert.generate(pair.getPrivate()));
        for (boolean webSocket : new boolean[]{true, false}) {
            String path = webSocket ? "/v1/sessions/ABCD/agent" : "/v1/roster?sha256=42";
            String key = webSocket ? "01".repeat(32) : "";
            String json = webSocket ? "" : "{\"name\":\"Écran\"}";
            var request = DeviceAccess.request(URI.create("https://relay.example/"), device, path,
                    webSocket ? null : Wire.utf8(json), key).build();
            assertNull(request.header("Authorization"));
            assertEquals(webSocket ? key : null, request.header("X-Session-Key"));
            assertEquals(Wire.base64(device.certificate().getEncoded()), request.header("X-Device-Certificate"));
            assertTrue(request.header("X-Device-Nonce").matches("[A-F0-9]{64}"));
            String text = "RD.Device.1\n" + request.method() + "\n" + path + "\n" + Wire.hash(json) + "\n" +
                    request.header("X-Device-Time") + "\n" + request.header("X-Device-Nonce") + "\n" + key;
            var verifier = Signature.getInstance("SHA256withECDSAinP1363Format");
            verifier.initVerify(pair.getPublic());
            verifier.update(Wire.utf8(text));
            assertTrue(verifier.verify(Wire.unbase64(request.header("X-Device-Signature"))));
        }
        var signer = generator.generateKeyPair();
        var relay = new PhoneAccess.Relay(URI.create("https://relay.example/"), "AB".repeat(32), device);
        var controller = new PhoneAccess.Identity(signer.getPrivate(), null, Wire.json("role", "fixture"), relay,
                List.of(), 0, relay.groupId());
        var request = DeviceAccess.accessRequest(controller, "CD".repeat(32), true, null, null);
        assertEquals(device.fingerprint(), Wire.hex(Wire.sha256(Wire.unbase64(request.header("X-Device-Certificate")))));
        assertNotNull(request.header("X-Device-Signature"));
        assertNotNull(request.header("X-Controller-Delegation"));
        String claim = "RemoteDebugger.UpdateAdmin.v1|" + request.header("X-Controller-Nonce") + "|" + relay.groupId()
                + "|support.relay|" + Wire.hash(request.header("X-Controller-Time") + "\n/v1/access");
        var verifier = Signature.getInstance("SHA256withECDSAinP1363Format");
        verifier.initVerify(signer.getPublic());
        verifier.update(Wire.utf8(claim));
        assertTrue(verifier.verify(Wire.unbase64(request.header("X-Controller-Proof"))));
        String ticket = "FE".repeat(32);
        var probe = DeviceAccess.accessRequest(controller, null, true, null, ticket);
        assertNull(probe.header("X-Controller-Proof"));
        var bytes = new okio.Buffer();
        probe.body().writeTo(bytes);
        var body = new org.json.JSONObject(bytes.readUtf8());
        assertEquals(3, body.length());
        assertEquals(device.fingerprint(), body.getString("fingerprint"));
        assertTrue(body.getBoolean("mobile"));
        assertEquals(ticket, body.getString("discovery"));
        assertThrows(UiError.Io.class, () -> DeviceAccess.accept(relay, "123456", true));
        assertThrows(UiError.Io.class, () -> DeviceAccess.grant(controller, device.fingerprint()));
    }

    @Test public void onlyTheApprovedPublicKeyCanControl() throws Exception {
        var generator = KeyPairGenerator.getInstance("EC");
        generator.initialize(new ECGenParameterSpec("secp256r1"));
        byte[] approved = generator.generateKeyPair().getPublic().getEncoded();
        byte[] other = generator.generateKeyPair().getPublic().getEncoded();
        String pin = Wire.hex(Wire.sha256(approved));
        assertTrue(PhoneAccess.isApprovedKey(Wire.base64(approved), pin));
        assertFalse(PhoneAccess.isApprovedKey(Wire.base64(other), pin));
        assertFalse(PhoneAccess.isApprovedKey(Wire.base64(approved), ""));
        var receiver = new PhoneAccess.Identity(null, null, null, null, List.of(), 0, "");
        assertFalse(receiver.canControl());
        assertThrows(UiError.Io.class, () -> new SupportClient(null, receiver));
    }

    @Test public void opensTheProtectedSetupFormatWithTheExactPassphrase() throws Exception {
        byte[] fixture = Wire.utf8("""
                {"format":"RemoteDebugger.ProtectedSetup.v1","profileId":"1234567890abcdef1234567890abcdef","salt":"HR0dHR0dHR0dHR0dHR0dHQ==","nonce":"MTExMTExMTExMTEx","ciphertext":"7bRRyt+S8ZbL1pH/tV5B4Tlx","tag":"BaD8I6yUjZ5juYWgwCeyTg=="}
                """);
        assertArrayEquals(Wire.utf8("fixture enrollment"),
                ProtectedPhoneSetup.open(fixture, "phrase de test chiffrée".toCharArray()));
        assertThrows(UiError.Io.class, () -> ProtectedPhoneSetup.open(fixture, "incorrect activation phrase".toCharArray()));
    }
}
