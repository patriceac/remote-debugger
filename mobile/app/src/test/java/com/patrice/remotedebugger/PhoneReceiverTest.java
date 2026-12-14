package com.patrice.remotedebugger;

import org.junit.Test;

import static android.accessibilityservice.AccessibilityService.*;
import static org.junit.Assert.*;

public class PhoneReceiverTest {
    @Test public void phoneGrantRequiresItsPairedKeyTokenAndBuild() {
        String token = "AB".repeat(32), binary = "12".repeat(32);
        var grant = new PhoneReceiver.Grant(token, "enrolled controller", binary, "PC-PATRICE");
        var valid = Wire.json("token", token, "binarySha256", binary);
        assertTrue(grant.authorizes("enrolled controller", valid));
        assertFalse(grant.authorizes("different key", valid));
        assertFalse(grant.authorizes("enrolled controller", Wire.json("token", "", "binarySha256", binary)));
        assertFalse(grant.authorizes("enrolled controller", Wire.json("token", token, "binarySha256", "00".repeat(32))));
        assertTrue(PhoneReceiver.VIEW_OPERATIONS.contains("ui.input"));
        assertTrue(PhoneReceiver.VIEW_OPERATIONS.contains("screen.lock"));
        assertFalse(PhoneReceiver.VIEW_OPERATIONS.contains("update.begin"));
        assertFalse(PhoneReceiver.VIEW_OPERATIONS.contains("maintenance.session"));
    }

    @Test public void screenLockIsExplicitAndARefusalCannotReportDisconnectSuccess() throws Exception {
        assertTrue(PhoneReceiver.sessionAction("screen.lock", Wire.json(), () -> true).optBoolean("lockRequested"));
        for (String action : new String[]{"session.disconnect", "session.end"}) {
            String result = action.equals("session.end") ? "ended" : "disconnected";
            var plain = PhoneReceiver.sessionAction(action, Wire.json(), () -> { throw new AssertionError(); });
            assertTrue(plain.optBoolean(result));
            assertFalse(plain.has("lockRequested"));
            var lock = Wire.json("lockScreen", true);
            var requested = PhoneReceiver.sessionAction(action, lock, () -> true);
            assertTrue(requested.optBoolean(result) && requested.optBoolean("lockRequested"));
            assertEquals("lock_failed", assertThrows(PhoneReceiver.Refused.class,
                    () -> PhoneReceiver.sessionAction(action, lock, () -> false)).code);
        }
    }

    @Test public void phoneAndControllerCompleteThePrivatePairingExchange() throws Exception {
        String secret = "38".repeat(32), binary = "12".repeat(32), fingerprint = "91".repeat(32);
        try (var phone = new PairExchange("agent", secret, fingerprint, binary);
             var controller = new PairExchange(secret, fingerprint, binary)) {
            exchangeRounds(phone, controller);
            assertTrue(phone.verifies(controller.proof("controller", ""), "controller", ""));
            String token = "AB".repeat(32);
            String proof = phone.proof("agent", token);
            assertTrue(controller.verifies(proof, token));
            assertFalse(controller.verifies(proof, "00".repeat(32)));
        }
    }

    @Test public void controllerWithADifferentPrivateSetupCannotProveAuthorization() throws Exception {
        String binary = "12".repeat(32), fingerprint = "91".repeat(32);
        try (var phone = new PairExchange("agent", "38".repeat(32), fingerprint, binary);
             var controller = new PairExchange("39".repeat(32), fingerprint, binary)) {
            assertThrows(org.bouncycastle.crypto.CryptoException.class, () -> exchangeRounds(phone, controller));
        }
    }

    private static void exchangeRounds(PairExchange phone, PairExchange controller) throws Exception {
        var phone1 = phone.round1(); var controller1 = controller.round1();
        phone.accept1(controller1); controller.accept1(phone1);
        var phone2 = phone.round2(); var controller2 = controller.round2();
        phone.accept2(controller2); controller.accept2(phone2);
        var phone3 = phone.round3(); var controller3 = controller.round3();
        phone.accept3(controller3); controller.accept3(phone3);
    }

    @Test public void edgeGesturesMatchAndroidNavigationAndLeaveAppGesturesAlone() {
        assertEquals(GLOBAL_ACTION_BACK, PhoneGestures.edgeAction(10, 800, 200, 820, 1080, 2400, 100, 1));
        assertEquals(GLOBAL_ACTION_HOME, PhoneGestures.edgeAction(400, 2380, 420, 2000, 1080, 2400, 250, 1));
        assertEquals(GLOBAL_ACTION_RECENTS, PhoneGestures.edgeAction(400, 2380, 420, 2000, 1080, 2400, 550, 1));
        assertEquals(GLOBAL_ACTION_QUICK_SETTINGS, PhoneGestures.edgeAction(400, 10, 420, 400, 1080, 2400, 200, 2));
        assertEquals(0, PhoneGestures.edgeAction(400, 340, 420, 900, 1080, 2400, 200, 2));
        assertTrue(PhoneRelay.publicIpv4("198.51.100.27"));
        assertFalse(PhoneRelay.publicIpv4("192.168.1.24"));
        assertFalse(PhoneRelay.publicIpv4("100.64.1.24"));
    }
}
