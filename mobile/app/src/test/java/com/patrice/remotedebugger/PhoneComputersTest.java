package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.junit.Test;

import java.util.List;

import static org.junit.Assert.*;

public class PhoneComputersTest {
    @Test public void importedComputersStayListedAndUseFreshDiscoveryForTheSameIdentity() throws Exception {
        String pin = "A1".repeat(32);
        var saved = PhoneComputers.read(new JSONArray().put(Wire.json("name", "Fixture PC", "fingerprint", pin.toLowerCase(java.util.Locale.ROOT),
                "host", "192.0.2.12", "port", 45832, "invitation", "1111111111111111", "wanHost", "fixture.example", "wanPort", 45833,
                "wake", Wire.json("macAddress", "001122334455", "destination", "", "port", 9))));

        var offline = PhoneComputers.merge(saved, List.of()).get(0);
        assertFalse(offline.online());
        assertEquals(9, offline.wake().port());
        assertEquals("Fixture PC", offline.peer().name());

        var live = new SupportClient.Peer("Fixture PC", "192.0.2.20", 45832, pin, "2222222222222222", "", 45832);
        var list = PhoneComputers.merge(saved, List.of(live));
        assertEquals(1, list.size());
        assertTrue(list.get(0).online());
        assertEquals(live.invitation(), list.get(0).peer().invitation());
        assertEquals("fixture.example", list.get(0).peer().wanHost());
        assertTrue(PhoneComputers.read(null).isEmpty());
    }
}
