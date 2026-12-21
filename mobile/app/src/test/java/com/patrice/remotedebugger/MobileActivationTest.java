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
        String mobileKey = PhoneAccess.mobileKeyHash(Wire.base64(signer.getPublic().getEncoded()));
        assertEquals(Wire.hex(Wire.sha256(signer.getPublic().getEncoded())), mobileKey);
        var request = DeviceAccess.accessRequest(controller, "CD".repeat(32), mobileKey, null, null);
        assertEquals(device.fingerprint(), Wire.hex(Wire.sha256(Wire.unbase64(request.header("X-Device-Certificate")))));
        assertNotNull(request.header("X-Device-Signature"));
        assertNotNull(request.header("X-Controller-Delegation"));
        String claim = "RemoteDebugger.UpdateAdmin.v1|" + request.header("X-Controller-Nonce") + "|" + relay.groupId()
                + "|support.relay|" + Wire.hash(request.header("X-Controller-Time") + "\n/v1/access");
        var verifier = Signature.getInstance("SHA256withECDSAinP1363Format");
        verifier.initVerify(signer.getPublic());
        verifier.update(Wire.utf8(claim));
        assertTrue(verifier.verify(Wire.unbase64(request.header("X-Controller-Proof"))));
        var bytes = new okio.Buffer();
        var self = DeviceAccess.accessRequest(controller, null, mobileKey, null, null);
        assertNotNull(self.header("X-Controller-Proof"));
        self.body().writeTo(bytes);
        assertEquals(mobileKey, new org.json.JSONObject(bytes.readUtf8()).getString("controllerKeySha256"));
        String ticket = "FE".repeat(32);
        var probe = DeviceAccess.accessRequest(controller, null, mobileKey, null, ticket);
        assertNull(probe.header("X-Controller-Proof"));
        probe.body().writeTo(bytes);
        var body = new org.json.JSONObject(bytes.readUtf8());
        assertEquals(4, body.length());
        assertEquals(mobileKey, body.getString("controllerKeySha256"));
        assertEquals(device.fingerprint(), body.getString("fingerprint"));
        assertTrue(body.getBoolean("mobile"));
        assertEquals(ticket, body.getString("discovery"));
        assertThrows(UiError.Io.class, () -> DeviceAccess.accept(relay, "123456", mobileKey));
        assertThrows(UiError.Io.class, () -> DeviceAccess.grant(controller, device.fingerprint()));
    }

    @Test public void controllerPairingRequiresMatchingWindowsApprovalAndSignedRole() throws Exception {
        var envelope = Wire.json();
        var approval = Wire.json("envelope", envelope);
        assertFalse(PhoneAccess.controllerApproval(approval, "receiver"));
        assertThrows(UiError.Io.class, () -> PhoneAccess.controllerApproval(approval, "controller"));
        approval.put("controller", true);
        assertTrue(PhoneAccess.controllerApproval(approval, "controller"));
        assertThrows(UiError.Io.class, () -> PhoneAccess.controllerApproval(approval, "receiver"));
        envelope.put("mobile", Wire.json());
        assertThrows(UiError.Io.class, () -> PhoneAccess.controllerApproval(approval, "controller"));
        assertFalse(PhoneAccess.controllerApproval(approval.put("controller", false), "receiver"));
        var receiver = new PhoneAccess.Identity(null, null, null, null, List.of(), 0, "");
        assertFalse(receiver.canControl());
        assertThrows(UiError.Io.class, () -> new SupportClient(null, receiver));
    }
}
