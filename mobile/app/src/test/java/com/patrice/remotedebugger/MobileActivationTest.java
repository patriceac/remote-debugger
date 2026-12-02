package com.patrice.remotedebugger;

import org.junit.Test;

import java.security.KeyPairGenerator;
import java.security.spec.ECGenParameterSpec;
import java.util.List;

import static org.junit.Assert.*;

public class MobileActivationTest {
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
