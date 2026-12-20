package com.patrice.remotedebugger;

import org.junit.Test;

import java.io.IOException;
import java.util.concurrent.TimeUnit;

import static org.junit.Assert.*;

public class PhoneStreamTest {
    private static PhoneStream.Frame frame(boolean avc, boolean key) {
        return new PhoneStream.Frame(new PhoneCapture.Geometry(800, 1280, "test"), 800, 1280, 0,
                new byte[]{1}, avc, key, 0);
    }

    @Test public void onlyActualRelayUsesEconomyAndBackpressureCannotRaiseItsLimits() throws Exception {
        var args = Wire.json("codec", "auto", "h264", true, "relayEconomy", true, "fps", 30, "maxWidth", 1920);
        var low = PhoneStream.Profile.requested(args, ConnectionRoute.RELAY);
        assertEquals(3, low.fps());
        assertEquals(1280, low.edge());
        assertEquals(55, low.quality());
        assertTrue(low.avc());
        var wan = PhoneStream.Profile.requested(args, ConnectionRoute.WAN);
        assertEquals(30, wan.fps());
        assertEquals(2_400_000, wan.bitrate());
        assertEquals(4_000_000, PhoneStream.Profile.requested(args, ConnectionRoute.LAN).bitrate());
        assertEquals(30, PhoneStream.Profile.requested(args.put("relayEconomy", false), ConnectionRoute.RELAY).fps());
        assertEquals(low, PhoneStream.Profile.requested(Wire.json("codec", "auto", "h264", true, "fps", 3), ConnectionRoute.RELAY));
        var stream = new PhoneStream(low);
        stream.sending(0, 1500);
        stream.acknowledge(0, System.nanoTime() + TimeUnit.SECONDS.toNanos(1));
        assertTrue(stream.bitrate() < low.bitrate());
        assertTrue(stream.quality() < low.quality());
        stream.sending(1, 1500);
        stream.acknowledge(1, System.nanoTime() + TimeUnit.SECONDS.toNanos(3));
        assertTrue(stream.jpegFps() <= 3);
    }

    @Test public void boundedWindowSendsAheadAndKeepsOnlyTheNewestJpeg() throws Exception {
        var stream = new PhoneStream(PhoneStream.Profile.requested(Wire.json(), ConnectionRoute.LAN));
        for (int i = 0; i < 3; i++) {
            var next = frame(false, true);
            stream.offer(next);
            assertSame(next, stream.next(500));
            stream.sending(i, 1500);
        }
        stream.offer(frame(false, true));
        var fresh = frame(false, true);
        stream.offer(fresh);
        assertNull(stream.next(1));
        stream.acknowledge(0, System.nanoTime());
        assertSame(fresh, stream.next(500));
        assertThrows(IOException.class, () -> stream.acknowledge(2, System.nanoTime()));
    }

    @Test public void directVideoCanCatchUpOneFrameButEconomyStillPacesEveryFrame() throws Exception {
        var args = Wire.json("codec", "auto", "h264", true, "relayEconomy", true, "fps", 30);
        for (boolean relay : new boolean[]{true, false}) {
            var stream = new PhoneStream(PhoneStream.Profile.requested(args, relay ? ConnectionRoute.RELAY : ConnectionRoute.WAN));
            var key = frame(true, true);
            var change = frame(true, false);
            stream.offer(key);
            stream.offer(change);
            assertSame(key, stream.next(0));
            assertSame(relay ? null : change, stream.next(0));
        }
    }

    @Test public void sustainedSlowWanLimitsCaptureAndStopsQueuingBehindAnUnacknowledgedPicture() throws Exception {
        var args = Wire.json("codec", "auto", "h264", true, "fps", 30);
        var stream = new PhoneStream(PhoneStream.Profile.requested(args, ConnectionRoute.WAN));
        for (int i = 0; i < 2; i++) {
            stream.sending(i, 1500);
            stream.acknowledge(i, System.nanoTime() + TimeUnit.SECONDS.toNanos(1 + i * 2));
        }
        stream.interaction();
        assertEquals(720, stream.captureProfile().edge());
        assertEquals(30, stream.captureProfile().fps());
        assertEquals(stream.profile, stream.captureProfile(System.nanoTime() + TimeUnit.SECONDS.toNanos(5)));
        stream.sending(2, 1500);
        stream.offer(frame(true, true));
        assertNull(stream.next(0));
        stream.acknowledge(2, System.nanoTime() + TimeUnit.SECONDS.toNanos(5));
        assertNotNull(stream.next(0));
    }

    @Test public void responsiveWanCanKeepThreeFramesInFlightAtThirtyFps() throws Exception {
        var stream = new PhoneStream(PhoneStream.Profile.requested(Wire.json("codec", "auto", "h264", true, "fps", 30), ConnectionRoute.WAN));
        stream.sending(0, 1500);
        stream.acknowledge(0, System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(75));
        stream.interaction();
        stream.sending(1, 1500);
        stream.sending(2, 1500);
        stream.offer(frame(true, true));
        assertNotNull(stream.next(0));
        stream.sending(3, 1500);
        stream.offer(frame(true, false));
        assertNull(stream.next(0));
    }

    @Test public void fastMotionRequiresDirectAvcOptInAndFallsBackOnceWithoutRaisingTheByteBudget() throws Exception {
        var args = Wire.json("codec", "auto", "h264", true, "fps", 30, "interactiveFps", 60);
        assertFalse(PhoneStream.Profile.requested(args, ConnectionRoute.RELAY).fastMotion());
        assertFalse(PhoneStream.Profile.requested(args, ConnectionRoute.LAN).fastMotion());
        var stream = new PhoneStream(PhoneStream.Profile.requested(args, ConnectionRoute.WAN));
        assertFalse(PhoneStream.Profile.requested(args.put("fps", 20), ConnectionRoute.WAN).fastMotion());
        assertEquals(30, stream.captureProfile().fps());
        stream.sending(0, 100);
        stream.acknowledge(0, System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(75));
        stream.interaction();
        assertEquals(60, stream.captureProfile().fps());
        assertEquals(320_000, stream.bitrate());
        stream.offer(frame(true, true));
        assertNotNull(stream.next(0));
        for (int i = 1; i <= 6; i++) {
            stream.sending(i, i == 6 ? 3596 : 100);
            stream.offer(frame(true, false));
            if (i < 6) assertNotNull(stream.next(0));
        }
        assertNull(stream.next(0));
        stream.disableFastMotion();
        stream.interaction();
        assertEquals(30, stream.captureProfile().fps());
        assertEquals(720, stream.captureProfile().edge());
    }

    @Test public void smallWanDeltasRecoverAfterAStallWithinTheByteAndFrameBudgets() throws Exception {
        var stream = new PhoneStream(PhoneStream.Profile.requested(Wire.json("codec", "auto", "h264", true, "fps", 30), ConnectionRoute.WAN));
        stream.sending(0, 3000);
        stream.acknowledge(0, System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(460));
        stream.interaction();
        stream.offer(frame(true, true));
        assertNotNull(stream.next(0));
        stream.sending(1, 2800);
        for (int i = 2; i <= 5; i++) {
            stream.offer(frame(true, false));
            assertNotNull(stream.next(0));
            stream.sending(i, 100);
        }
        stream.offer(frame(true, false));
        assertNull(stream.next(0));
    }

    @Test public void wanPipelinesTwoFramesAndResumesAtAKeyAfterDroppingAStaleDelta() throws Exception {
        var args = Wire.json("codec", "auto", "h264", true, "fps", 30);
        var stream = new PhoneStream(PhoneStream.Profile.requested(args, ConnectionRoute.WAN));
        stream.interaction();
        var delta = frame(true, false);
        stream.offer(frame(true, true));
        assertNotNull(stream.next(0));
        stream.sending(0, 1500);
        stream.offer(delta);
        assertSame(delta, stream.next(0));
        stream.sending(1, 1500);
        assertFalse(stream.offer(delta));
        assertNull(stream.next(0));
        assertTrue(stream.offer(delta));
        stream.acknowledge(0, System.nanoTime());
        stream.offer(delta);
        assertNull(stream.next(0));
        var sync = frame(true, true);
        stream.offer(sync);
        assertSame(sync, stream.next(0));
    }

    @Test public void droppingVideoReferencesRequiresAnIndependentFrame() throws Exception {
        var stream = new PhoneStream(PhoneStream.Profile.requested(Wire.json("codec", "auto", "h264", true), ConnectionRoute.LAN));
        var delta = frame(true, false);
        stream.offer(delta);
        assertNull(stream.next(1));
        stream.offer(frame(true, true));
        stream.offer(delta);
        stream.offer(delta);
        assertTrue(stream.offer(delta));
        stream.offer(delta);
        assertNull(stream.next(1));
        var sync = frame(true, true);
        stream.offer(sync);
        assertSame(sync, stream.next(500));
    }
}
