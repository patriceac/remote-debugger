package com.patrice.remotedebugger;

import org.junit.Test;
import java.util.List;

import static org.junit.Assert.*;

public class PhonePairingTest {
    @Test public void verificationDigitsMatchWindowsAndQrNeverOpensUrls() throws Exception {
        String token = "A".repeat(64);
        assertEquals("7687", PhonePairing.digits("phone-signing", "phone-exchange", token));
        assertEquals(token, PhonePairing.qrToken("RDPAIR1:" + token));
        assertThrows(PhonePairing.Failure.class, () -> PhonePairing.qrToken("https://example.org/install#" + token));
        assertThrows(PhonePairing.Failure.class, () -> PhonePairing.qrToken("RDPAIR1:123456"));
    }

    @Test public void receivingSupportDoesNotAuthorizeEnrollingOrSharingInstallers() {
        var receiver = new PhoneAccess.Identity(null, null, null, null, List.of(), 0, "");
        var attempt = new PhonePairing(null, receiver, "Receiver");
        assertThrows(UiError.Io.class, () -> PhoneAccess.approveReceiver(receiver, "a", "b"));
        assertEquals(403, assertThrows(PhonePairing.Failure.class, attempt::installer).code());
        assertEquals(403, assertThrows(PhonePairing.Failure.class, () -> attempt.claim("482917")).code());
    }
}
