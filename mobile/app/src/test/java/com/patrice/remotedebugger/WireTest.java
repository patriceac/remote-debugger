package com.patrice.remotedebugger;

import org.junit.Test;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;

import static org.junit.Assert.*;

public class WireTest {
    @Test public void surfaceEncodeDurationIsSentInMillisecondsOnlyWithMatchingClocks() throws IOException {
        var buffer = new ByteArrayOutputStream();
        long elapsed = PhoneAvc.encodeTimeUs(40_012_500, 40_000_000);
        Wire.writePacket(new DataOutputStream(buffer), 2, 4, 17, elapsed, new byte[]{1});
        var packet = new DataInputStream(new ByteArrayInputStream(buffer.toByteArray()));
        packet.skipNBytes(4 + 1 + 8 + 8);
        assertEquals(12.5, packet.readDouble(), 0.001);
        assertEquals(0, PhoneAvc.encodeTimeUs(40_012_500, 43_000_000));
        assertEquals(0, PhoneAvc.encodeTimeUs(40_012_500, 5));
    }

    @Test public void fileAcknowledgementsAndPayloadsUseBigEndianFraming() throws Exception {
        var memory = new ByteArrayOutputStream();
        var output = new DataOutputStream(memory);
        Wire.write(output, 2097152);
        output.writeInt(Wire.PACKET_HEADER + 3);
        output.writeByte(1);
        output.writeLong(9);
        output.writeLong(0);
        output.writeDouble(0);
        output.write(new byte[]{1, 2, 3});
        var input = new DataInputStream(new ByteArrayInputStream(memory.toByteArray()));
        assertEquals(2097152, ((Number) Wire.read(input)).intValue());
        var frame = Wire.readPacket(input);
        assertEquals(9, frame.sequence());
        assertArrayEquals(new byte[]{1, 2, 3}, frame.payload());
        assertThrows(IOException.class, () -> Wire.read(new DataInputStream(new ByteArrayInputStream(new byte[]{0x7f, 0, 0, 0}))));
    }

    @Test public void uploadAcceptsNamesAndRejectsDirectoryEscapes() {
        assertEquals("C:\\Temp\\a b.txt", MobileFiles.target("C:\\Temp", "a b.txt"));
        assertEquals("C:\\", MobileFiles.parent("C:\\Temp"));
        assertThrows(IllegalArgumentException.class, () -> MobileFiles.target("C:\\Temp", "..\\data.txt"));
        assertThrows(IllegalArgumentException.class, () -> MobileFiles.target("C:\\Temp", "alternate:stream"));
    }
}
