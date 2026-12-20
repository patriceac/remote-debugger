package com.patrice.remotedebugger;

import android.media.MediaCodecInfo.CodecProfileLevel;

import org.junit.Test;

import java.nio.ByteBuffer;

import static org.junit.Assert.*;

public class PhoneAvcTest {
    @Test public void onlyDirectWanTriesHighBeforeTheDefaultEncoderProfile() throws Exception {
        var args = Wire.json("codec", "auto", "h264", true, "relayEconomy", true);
        for (var route : new ConnectionRoute[]{ConnectionRoute.LAN, ConnectionRoute.RELAY})
            assertArrayEquals(new int[]{0}, PhoneAvc.highLevels(PhoneStream.Profile.requested(args, route)));
        assertArrayEquals(new int[]{CodecProfileLevel.AVCLevel4, 0},
                PhoneAvc.highLevels(PhoneStream.Profile.requested(args, ConnectionRoute.WAN)));
        assertArrayEquals(new int[]{CodecProfileLevel.AVCLevel31, 0},
                PhoneAvc.highLevels(PhoneStream.Profile.requested(args.put("maxWidth", 720), ConnectionRoute.WAN)));
    }

    @Test public void gatesDeltasAndPrefixesEveryIdrWithTheCurrentParameterSets() {
        var packets = new PhoneAvc.Packets();
        var delta = ByteBuffer.wrap(new byte[]{0, 0, 1, 0x41, 5});
        assertNull(packets.accept(delta));
        assertNull(packets.accept(ByteBuffer.wrap(new byte[]{9, 0, 0, 0, 1, 0x67, 1, 9}, 1, 6)));
        assertNull(packets.accept(ByteBuffer.wrap(new byte[]{0, 0, 1, 0x68, 2})));
        var idr = ByteBuffer.wrap(new byte[]{0, 0, 1, 0x65, 3});
        var first = packets.accept(idr);
        assertTrue(first.keyFrame());
        assertArrayEquals(new byte[]{0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3}, first.data());
        assertFalse(packets.accept(delta).keyFrame());
        assertArrayEquals(first.data(), packets.accept(idr).data());
        assertArrayEquals(first.data(), packets.accept(ByteBuffer.wrap(first.data())).data());
    }

    @Test public void convertsLengthPrefixedNalsAndRejectsBrokenOrUndecodableSamples() {
        var packets = new PhoneAvc.Packets();
        assertThrows(IllegalArgumentException.class, () -> packets.accept(ByteBuffer.wrap(new byte[]{0, 0, 1, 0x65})));
        assertThrows(IllegalArgumentException.class, () -> packets.accept(ByteBuffer.wrap(new byte[]{0, 0, 0, 2, 0x41})));
        assertThrows(IllegalArgumentException.class, () -> packets.accept(ByteBuffer.allocate(Wire.MAX_FRAME)));
        assertNull(packets.accept(ByteBuffer.wrap(new byte[]{0, 0, 0, 2, 0x67, 1, 0, 0, 0, 2, 0x68, 2})));
        var frame = packets.accept(ByteBuffer.wrap(new byte[]{0, 0, 0, 2, 0x65, 3}));
        assertArrayEquals(new byte[]{0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3}, frame.data());
        var shortDelta = ByteBuffer.allocate(304).putInt(300).put((byte) 0x41);
        shortDelta.rewind();
        assertEquals(1, ByteBuffer.wrap(packets.accept(shortDelta).data()).getInt());
    }
}
