package com.patrice.remotedebugger;

import java.io.IOException;

import org.junit.Test;

import static org.junit.Assert.*;

public class PhoneSessionEndTest {
    @Test public void streamEndDistinguishesClosingSharingFromATransportError() {
        var ended = Wire.json("type", "session_ended", "message", "The phone stopped sharing.");
        var failure = Wire.json("type", "stream_error", "message", "The screen is unavailable.");

        var rejection = assertThrows(SupportClient.Rejected.class, () -> SupportClient.screenControl(ended, null));
        assertEquals("session_ended", rejection.code);
        assertEquals("The phone stopped sharing.", rejection.getMessage());
        assertFalse(assertThrows(IOException.class, () -> SupportClient.screenControl(failure, null)) instanceof SupportClient.Rejected);
    }
}
