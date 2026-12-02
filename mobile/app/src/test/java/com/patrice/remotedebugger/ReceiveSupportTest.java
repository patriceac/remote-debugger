package com.patrice.remotedebugger;

import org.junit.Test;

import static org.junit.Assert.assertEquals;

public class ReceiveSupportTest {
    @Test public void noticeUsesTheConnectionTimeAndEndsAtEightSeconds() {
        long connectedAt = 12_000;

        assertEquals(8_000, ReceiveSupport.remainingMillis(connectedAt, connectedAt));
        assertEquals(3_000, ReceiveSupport.remainingMillis(connectedAt, connectedAt + 5_000));
        assertEquals(1, ReceiveSupport.remainingMillis(connectedAt, connectedAt + 7_999));
        assertEquals(0, ReceiveSupport.remainingMillis(connectedAt, connectedAt + 8_000));
        assertEquals(0, ReceiveSupport.remainingMillis(connectedAt, connectedAt + 20_000));
    }
}
