package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.junit.Test;

import java.net.InetAddress;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.TimeUnit;

import static com.patrice.remotedebugger.ConnectionRoute.*;
import static org.junit.Assert.*;

public class ConnectionRouteTest {
    @Test public void wanInteractionPulseTapersThenStops() {
        assertEquals(40, MainActivity.pulseInterval(-1));
        assertEquals(250, MainActivity.pulseInterval(0));
        assertEquals(0, MainActivity.pulseInterval(30_000));
        assertEquals(4500, MainActivity.pulseBackoffUntil(1000, 1500));
    }

    @Test public void windowsMappingRetriesQuicklyTwiceThenReturnsToNormalProbes() {
        var pc = new SupportClient.Peer("PC", "", 45832, "A1".repeat(32), "1111111111111111", "", 45832);
        assertTrue(SupportClient.probeWindowsWan(pc, RELAY));
        assertFalse(SupportClient.probeWindowsWan(pc, LAN));
        assertFalse(SupportClient.probeWindowsWan(pc, WAN));
        assertFalse(SupportClient.probeWindowsWan(pc.paired(pc.fingerprint(), "android"), RELAY));
        assertEquals(TimeUnit.SECONDS.toNanos(2), SupportClient.directRetryNanos(pc, 1));
        assertEquals(TimeUnit.SECONDS.toNanos(5), SupportClient.directRetryNanos(pc, 2));
        assertEquals(TimeUnit.SECONDS.toNanos(20), SupportClient.directRetryNanos(pc, 3));
        assertEquals(TimeUnit.SECONDS.toNanos(20), SupportClient.directRetryNanos(pc.paired(pc.fingerprint(), "android"), 1));
    }

    @Test public void wanProbePrefersIpv4WithoutDroppingIpv6Fallback() throws Exception {
        var v6 = InetAddress.getByName("2001:db8::1");
        var v4 = InetAddress.getByName("192.0.2.1");
        assertEquals(List.of(v4, v6), DesktopTransport.probeAddresses(List.of(v6, v4)));
        assertEquals(List.of(v6), DesktopTransport.probeAddresses(List.of(v6)));
    }

    @Test public void wifiLossStartsRelayAndProbesWanWithoutRetryingTheLostLan() {
        var pc = new SupportClient.Peer("PC", "192.168.1.18", 45832, "A1".repeat(32), "1111111111111111", "pc.example", 55001);
        var lan = new SupportClient.Address(pc.host(), pc.port());
        var wan = new SupportClient.Address(pc.wanHost(), pc.wanPort());
        var relay = new SupportClient.Address("", 443);
        assertEquals(List.of(relay, wan), SupportClient.routeAddresses(pc, null, false, SupportClient.RouteOrder.RELAY_FIRST));
        assertEquals(List.of(wan), SupportClient.routeAddresses(pc, null, false, SupportClient.RouteOrder.DIRECT_ONLY));
        assertEquals(List.of(lan, wan, relay), SupportClient.routeAddresses(pc, null, true, SupportClient.RouteOrder.DIRECT_FIRST));
    }

    @Test public void verifiedPcCanSupplyATemporaryWanUnlessOneWasSaved() {
        var pc = new SupportClient.Peer("PC-PATRICE", "", 45832, "A1".repeat(32), "1111111111111111", "", 45832);
        var candidates = new JSONArray()
                .put(Wire.json("host", "192.168.1.18", "port", 45832))
                .put(Wire.json("host", "100.64.1.2", "port", 45832))
                .put(Wire.json("host", "203.0.113.17", "port", 443));
        var reply = Wire.json("candidates", candidates);
        assertNull(SupportClient.reportedWan(pc, reply));
        candidates.put(Wire.json("host", "203.0.113.17", "port", 45832));
        assertEquals(new SupportClient.Address("203.0.113.17", 45832), SupportClient.reportedWan(pc, reply));
        var manual = pc.withWan("pc.example", 55001);
        assertNull(SupportClient.reportedWan(manual, reply));
        var unverified = pc.paired("", "");
        assertNull(SupportClient.reportedWan(unverified, reply));
    }

    @Test public void relayCanRecoverTheVerifiedPcOnThisWifiBeforeTryingWan() throws Exception {
        var pc = new SupportClient.Peer("PC", "", 45832, "A1".repeat(32), "1111111111111111", "pc.example", 55001);
        var local = InetAddress.getByName("192.168.1.16");
        var candidates = new JSONArray();
        for (String host : List.of("172.24.0.1", "192.168.1.16", "192.168.1.127", "192.168.1.128", "pc.example", "203.0.113.17"))
            candidates.put(Wire.json("host", host, "port", 45832));
        candidates.put(Wire.json("host", "192.168.1.18", "port", 65536));
        var reply = Wire.json("candidates", candidates);
        assertNull(SupportClient.reportedLan(pc, reply, local, 25));
        candidates.put(Wire.json("host", "192.168.1.18", "port", 45832));
        assertNull(SupportClient.reportedLan(pc.paired("", ""), reply, local, 25));
        var lan = SupportClient.reportedLan(pc, reply, local, 25);
        assertEquals(new SupportClient.Address("192.168.1.18", 45832), lan);
        var target = pc.withLan(lan);
        assertEquals(List.of(lan, new SupportClient.Address("pc.example", 55001)), SupportClient.directAddresses(target, null));
        assertEquals(pc.invitation(), target.invitation());
        assertTrue(pc.host().isEmpty());
    }

    @Test public void mappedPortFollowsLanAndSavedWanAndStaysOutOfTheSavedPeer() {
        var pc = new SupportClient.Peer("PC", "192.168.1.18", 45832, "A1".repeat(32), "1111111111111111", "pc.example", 55001);
        var reply = Wire.json("wan", Wire.json("host", "203.0.113.17", "port", 51234));
        var mapped = SupportClient.reportedWan(pc, reply);
        assertEquals(List.of(new SupportClient.Address("192.168.1.18", 45832), new SupportClient.Address("pc.example", 55001),
                new SupportClient.Address("203.0.113.17", 51234)), SupportClient.directAddresses(pc, mapped));
        assertEquals("pc.example", pc.json().optString("wanHost"));
        assertNull(SupportClient.reportedWan(pc.paired("", ""), reply));
        assertNull(SupportClient.reportedWan(pc, Wire.json("wan", Wire.json("host", "192.168.1.24", "port", 51234))));
        assertNull(SupportClient.reportedWan(pc, Wire.json("wan", Wire.json("host", "203.0.113.17", "port", 65536))));
    }

    @Test public void manualAddressesUseTheConnectedEndpoint() throws Exception {
        assertEquals(LAN, direct(InetAddress.getByName("192.168.10.2")));
        assertEquals(LAN, direct(InetAddress.getByName("fd12::a")));
        assertEquals(WAN, direct(InetAddress.getByName("203.0.113.17")));
    }

    @Test public void onlyADecodedDirectFrameCanRetireTheRelay() throws Exception {
        var frames = new ArrayList<ConnectionRoute>();
        var handoff = new SupportClient.Handoff<String>((packet, geometry, route) -> packet.payload().length > 0 && frames.add(route));
        var good = new Wire.Packet(1, 0, new byte[]{1});
        assertTrue(handoff.present(null, good, null, RELAY));
        assertFalse(handoff.present("failed LAN", new Wire.Packet(1, 0, new byte[0]), null, LAN));
        assertFalse(handoff.present("failed", new Wire.Packet(1, 0, new byte[0]), null, WAN));
        assertTrue(handoff.present(null, good, null, RELAY));
        assertTrue(handoff.present("direct", good, null, WAN));
        assertFalse(handoff.present(null, good, null, RELAY));
        assertEquals("direct", handoff.finish());
        assertEquals(List.of(RELAY, RELAY, WAN), frames);
    }

    @Test public void wifiCanTakeOverALiveWanWithoutAcceptingLateFrames() throws Exception {
        var frames = new ArrayList<ConnectionRoute>();
        var handoff = new SupportClient.Handoff<String>((packet, geometry, route) -> packet.payload().length > 0 && frames.add(route));
        var good = new Wire.Packet(1, 0, new byte[]{1});
        assertTrue(handoff.present(null, good, null, RELAY));
        assertTrue(handoff.present("wan", good, null, WAN));
        assertFalse(handoff.present("lan", new Wire.Packet(1, 0, new byte[0]), null, LAN));
        assertTrue(handoff.present("wan", good, null, WAN));
        assertTrue(handoff.present("lan", good, null, LAN));
        assertFalse(handoff.present("wan", good, null, WAN));
        assertFalse(handoff.present(null, good, null, RELAY));
        assertTrue(handoff.present("lan", good, null, LAN));
        assertEquals("lan", handoff.finish());
        assertEquals(List.of(RELAY, WAN, WAN, LAN, LAN), frames);
    }
}
