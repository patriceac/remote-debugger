package com.patrice.remotedebugger;

import org.junit.Test;

import static org.junit.Assert.assertEquals;

public class ReceiveSupportTest {
    @Test public void sharingNamesTheControllerAndShowsOnlyItsActualAccess() {
        var state = new PhoneReceiveService.State(true, true, false, true, "", "Studio PC", "", 100);
        var panel = ReceiveSupport.panel(state, "Pixel 6", true, true, true);
        assertEquals("Studio PC", panel.name());
        assertEquals(R.string.receive_can_control, panel.message());
        assertEquals(R.string.stop_sharing, panel.action());
        assertEquals(R.string.receive_can_view, ReceiveSupport.panel(state, "Pixel 6", true, false, true).message());
    }

    @Test public void waitingForConsentDoesNotClaimThatTheScreenIsShared() {
        var state = new PhoneReceiveService.State(true, false, true, true, "", "Studio PC", "", 0);
        var panel = ReceiveSupport.panel(state, "Pixel 6", true, true, true);
        assertEquals(R.string.waiting_for_android_sharing, panel.status());
        assertEquals("Pixel 6", panel.name());
        assertEquals(R.string.cancel, panel.action());
    }

    @Test public void missingNotificationsAndWaitingAreDifferentFromSharing() {
        var idle = new PhoneReceiveService.State(false, false, false, false, "", "", "", 0);
        assertEquals(R.string.allow_notifications, ReceiveSupport.panel(idle, "Pixel", true, true, false).action());
        var waiting = new PhoneReceiveService.State(true, true, false, true, "", "", "", 0);
        assertEquals(R.string.waiting_for_controller, ReceiveSupport.panel(waiting, "Pixel", true, true, true).status());
    }

    @Test public void noticeUsesTheConnectionTimeAndEndsAtEightSeconds() {
        long connectedAt = 12_000;

        assertEquals(8_000, ReceiveSupport.remainingMillis(connectedAt, connectedAt));
        assertEquals(3_000, ReceiveSupport.remainingMillis(connectedAt, connectedAt + 5_000));
        assertEquals(1, ReceiveSupport.remainingMillis(connectedAt, connectedAt + 7_999));
        assertEquals(0, ReceiveSupport.remainingMillis(connectedAt, connectedAt + 8_000));
        assertEquals(0, ReceiveSupport.remainingMillis(connectedAt, connectedAt + 20_000));
    }
}
