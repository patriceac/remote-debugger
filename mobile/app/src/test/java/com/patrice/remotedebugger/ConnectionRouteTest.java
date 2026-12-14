package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.junit.Test;

import java.net.InetAddress;
import java.util.ArrayList;
import java.util.List;

import static com.patrice.remotedebugger.ConnectionRoute.*;
import static org.junit.Assert.*;

public class ConnectionRouteTest {
    @Test public void verifiedPcCanSupplyATemporaryWanUnlessOneWasSaved() {
        var pc = new SupportClient.Peer("PC-PATRICE", "", 45832, "A1".repeat(32), "1111111111111111", "", 45832);
        var candidates = new JSONArray()
                .put(Wire.json("host", "192.168.1.18", "port", 45832))
                .put(Wire.json("host", "100.64.1.2", "port", 45832))
                .put(Wire.json("host", "203.0.113.17", "port", 443));
        var reply = Wire.json("candidates", candidates);
        assertSame(pc, SupportClient.reportedWan(pc, reply));
        candidates.put(Wire.json("host", "203.0.113.17", "port", 45832));
        assertEquals(pc.withWan("203.0.113.17", 45832), SupportClient.reportedWan(pc, reply));
        var manual = pc.withWan("pc.example", 55001);
        assertSame(manual, SupportClient.reportedWan(manual, reply));
        var unverified = pc.paired("", "");
        assertSame(unverified, SupportClient.reportedWan(unverified, reply));
    }

    @Test public void manualAddressesUseTheConnectedEndpoint() throws Exception {
        assertEquals(LAN, direct(InetAddress.getByName("192.168.10.2")));
        assertEquals(LAN, direct(InetAddress.getByName("fd12::a")));
        assertEquals(WAN, direct(InetAddress.getByName("203.0.113.17")));
    }

    @Test public void onlyADecodedDirectFrameCanRetireTheRelay() {
        var frames = new ArrayList<ConnectionRoute>();
        var handoff = new SupportClient.Handoff<String>((jpeg, geometry, route) -> jpeg.length > 0 && frames.add(route));
        byte[] good = {1};
        assertTrue(handoff.present(null, good, null, RELAY));
        assertFalse(handoff.present("failed", new byte[0], null, WAN));
        assertTrue(handoff.present(null, good, null, RELAY));
        assertTrue(handoff.present("direct", good, null, WAN));
        assertFalse(handoff.present(null, good, null, RELAY));
        assertEquals("direct", handoff.finish());
        assertEquals(List.of(RELAY, RELAY, WAN), frames);
    }
}
