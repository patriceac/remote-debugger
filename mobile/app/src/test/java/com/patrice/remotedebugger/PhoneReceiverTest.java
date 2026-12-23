package com.patrice.remotedebugger;

import org.junit.Test;
import java.net.Inet4Address;

import static android.accessibilityservice.AccessibilityService.*;
import static org.junit.Assert.*;

public class PhoneReceiverTest {
    @Test public void onlyOwnRevocationDropsEnrollmentAndOnlyExplicitPermissionAllowsAccess() throws Exception {
        DeviceAccess.decision(204, true);
        assertTrue(assertThrows(DeviceAccess.Denied.class, () -> DeviceAccess.decision(410, true)).own);
        var target = assertThrows(DeviceAccess.Denied.class, () -> DeviceAccess.decision(410, false));
        assertTrue(target.revoked);
        assertFalse(target.own);
        var controller = assertThrows(DeviceAccess.Denied.class, () -> DeviceAccess.decision(403, true));
        assertFalse(controller.own);
        assertFalse(controller.revoked);
        for (int status : new int[]{200, 302, 401, 429, 503})
            assertThrows(UiError.Io.class, () -> DeviceAccess.decision(status, true));
    }

    @Test public void activeSharingRequiresAndroidCaptureAndAConnectedController() {
        assertFalse(new PhoneReceiveService.State(true, false, true, true, "", "PC", "", 0).activelySharing());
        assertFalse(new PhoneReceiveService.State(true, true, false, true, "", "", "", 0).activelySharing());
        assertTrue(new PhoneReceiveService.State(true, true, false, true, "", "PC", "", 100).activelySharing());
        assertFalse(new PhoneReceiveService.State(false, false, false, false, "", "", "", 0).activelySharing());
    }

    @Test public void screenHoldCannotOutlastContactOrAccess() {
        assertEquals(5_000, PhoneReceiver.remainingMillis(10_000, 15_000, 10_000));
        assertEquals(1, PhoneReceiver.remainingMillis(10_000, 50_000, 39_999));
        assertEquals(0, PhoneReceiver.remainingMillis(10_000, 50_000, 40_000));
        assertEquals(0, PhoneReceiver.remainingMillis(10_000, 0, 10_001));
    }

    @Test public void listenerFromPreviousWifiIsNotACellularCandidate() throws Exception {
        var bound = (Inet4Address) Inet4Address.getByName("192.168.1.5");
        assertTrue(PhoneReceiver.listenerCurrent(bound, bound));
        assertFalse(PhoneReceiver.listenerCurrent(bound, null));
        assertFalse(PhoneReceiver.listenerCurrent(bound, (Inet4Address) Inet4Address.getByName("192.168.1.6")));
    }

    @Test public void callbackRequiresTwoDistinctRelayObservedPublicIpv4Addresses() {
        assertNotNull(PhoneRelay.Observed.from("1.1.1.1", "8.8.8.8"));
        for (String invalid : new String[]{"", "example.org", "::1", "999.1.1.1", "008.8.8.8", "0.1.2.3",
                "127.0.0.1", "10.1.2.3", "172.20.1.2", "192.168.1.2", "100.64.1.1", "169.254.1.2", "192.0.0.1",
                "192.0.2.7", "198.18.0.2", "198.51.100.27", "203.0.113.1", "224.1.2.3", "255.255.255.255", "8.8.8.8"}) {
            assertNull(invalid, PhoneRelay.Observed.from(invalid, "8.8.8.8"));
            assertNull(invalid, PhoneRelay.Observed.from("8.8.8.8", invalid));
        }
    }

    @Test public void directCallbackKeepsTheOriginalGrantAndDestination() throws Exception {
        var grant = new PhoneReceiver.Grant("AB".repeat(32), "controller", "02".repeat(32), "PC", "F1".repeat(32));
        var peer = PhoneRelay.Observed.from("1.1.1.1", "8.8.8.8");
        String ticket = "AE".repeat(32);
        var args = Wire.json("ticket", ticket, "port", 54321);
        var first = PhoneReceiver.Callback.request(grant, peer, null, args);
        assertEquals("8.8.8.8", first.endpoint().getAddress().getHostAddress());
        assertEquals(54321, first.endpoint().getPort());
        assertArrayEquals(Wire.utf8("R" + ticket), first.preface());
        var next = PhoneReceiver.Callback.request(grant, null, first, Wire.json("ticket", "BD".repeat(32), "port", 54321));
        assertSame(first.endpoint(), next.endpoint());
        var stale = new PhoneReceiver.Grant(grant.token(), grant.publicKey(), grant.binary(), grant.name(), grant.controllerFingerprint());
        assertThrows(PhoneReceiver.Refused.class, () -> PhoneReceiver.Callback.request(stale, null, first, args));
        assertThrows(PhoneReceiver.Refused.class, () -> PhoneReceiver.Callback.request(grant, null, null, args));
        assertThrows(PhoneReceiver.Refused.class, () -> PhoneReceiver.Callback.request(grant, null, first,
                Wire.json("ticket", ticket, "port", 54322)));
        for (var invalid : new org.json.JSONObject[]{Wire.json("ticket", ticket, "port", 1023),
                Wire.json("ticket", ticket, "port", 65536), Wire.json("ticket", ticket, "port", "54321"),
                Wire.json("ticket", ticket.toLowerCase(), "port", 54321),
                Wire.json("ticket", ticket, "port", 54321, "host", "1.2.3.4")})
            assertThrows(PhoneReceiver.Refused.class, () -> PhoneReceiver.Callback.request(grant, peer, null, invalid));
    }

    @Test public void waitingReceiverAcceptsVerifiedControllersButSharingPinsThePairedKey() {
        var grant = new PhoneReceiver.Grant("AB".repeat(32), "paired", "12".repeat(32), "PC", "F1".repeat(32));
        assertTrue(PhoneReceiver.acceptsController(false, null, "other"));
        assertTrue(PhoneReceiver.acceptsController(false, grant, "paired"));
        assertFalse(PhoneReceiver.acceptsController(false, grant, "other"));
        assertFalse(PhoneReceiver.acceptsController(true, null, "other"));
        assertFalse(PhoneReceiver.acceptsController(true, grant, "paired"));
    }

    @Test public void phoneGrantRequiresItsPairedKeyTokenAndBuild() {
        String token = "AB".repeat(32), binary = "12".repeat(32);
        var grant = new PhoneReceiver.Grant(token, "enrolled controller", binary, "PC-PATRICE", "F1".repeat(32));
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
