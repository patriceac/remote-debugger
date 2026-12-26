package com.patrice.remotedebugger;

import java.io.IOException;

import org.junit.Test;

import static org.junit.Assert.*;

public class PhoneSessionEndTest {
    @Test public void onlyExplicitShutdownEndsAnActivePcOrPhoneSession() throws Exception {
        SupportClient.checkShutdown(Wire.json("shuttingDown", "true"));
        SupportClient.checkShutdown(Wire.json("shuttingDown", false));
        SupportClient.checkShutdown(PhoneReceiver.endControl(false));
        assertEquals("device_shutting_down", assertThrows(SupportClient.Rejected.class,
                () -> SupportClient.checkShutdown(Wire.json("shuttingDown", true))).code);
        assertEquals("device_shutting_down", assertThrows(SupportClient.Rejected.class,
                () -> SupportClient.screenControl(PhoneReceiver.endControl(true), null)).code);
        assertEquals("device_shutting_down", assertThrows(SupportClient.Rejected.class,
                () -> SupportClient.screenControl(Wire.json("type", "session_ended", "error", "device_shutting_down"), null)).code);
    }

    @Test public void streamEndDistinguishesClosingSharingFromATransportError() {
        var ended = Wire.json("type", "session_ended", "message", "The phone stopped sharing.");
        var failure = Wire.json("type", "stream_error", "message", "The screen is unavailable.");

        var rejection = assertThrows(SupportClient.Rejected.class, () -> SupportClient.screenControl(ended, null));
        assertEquals("session_ended", rejection.code);
        assertEquals("The phone stopped sharing.", rejection.getMessage());
        assertFalse(assertThrows(IOException.class, () -> SupportClient.screenControl(failure, null)) instanceof SupportClient.Rejected);
    }
}
