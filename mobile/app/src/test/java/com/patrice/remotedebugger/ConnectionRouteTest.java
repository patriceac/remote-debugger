package com.patrice.remotedebugger;

import org.junit.Test;

import java.net.InetAddress;
import java.util.ArrayList;
import java.util.List;

import static com.patrice.remotedebugger.ConnectionRoute.*;
import static org.junit.Assert.*;

public class ConnectionRouteTest {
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
