package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.junit.Test;

import java.util.Collections;
import java.util.List;
import java.util.Set;

import static org.junit.Assert.*;

public class PhoneComputersTest {
    @Test public void pairedPcMissingFromEnrollmentSurvivesRelayRotationAndRestart() throws Exception {
        var pc = new SupportClient.Peer("PC-PATRICE", "", 45832, "A1".repeat(32), "1111111111111111", "pc.example", 55001);
        var saved = PhoneComputers.remember(List.of(), pc);
        var restored = PhoneComputers.read(new JSONArray().put(saved.get(0).peer().json()));
        assertFalse(PhoneComputers.merge(restored, List.of(), Set.of()).get(0).online());
        var fresh = new SupportClient.Peer(pc.name(), "", 45832, pc.fingerprint(), "2222222222222222", "", 45832);
        assertSame(restored, PhoneComputers.remember(restored, fresh));
        var rows = PhoneComputers.merge(restored, List.of(fresh), Set.of());
        assertEquals(1, rows.size());
        assertEquals(fresh.invitation(), rows.get(0).peer().invitation());
        assertEquals(55001, rows.get(0).peer().wanPort());
        assertTrue(PhoneComputers.merge(restored, List.of(fresh), Set.of(pc.fingerprint())).isEmpty());
    }

    @Test public void onlyANewInvitationForTheSameDeviceEndsReconnection() {
        var old = new SupportClient.Peer("PC", "", 45832, "A1".repeat(32), "1111111111111111", "", 45832);
        var other = new SupportClient.Peer("PC", "", 45832, "B2".repeat(32), "2222222222222222", "", 45832);
        var lan = new SupportClient.Peer("PC", "192.0.2.12", 45832, old.fingerprint(), "", "", 45832);
        var fresh = new SupportClient.Peer("Renamed", "", 45832, old.fingerprint(), "3333333333333333", "", 45832);
        assertFalse(PhoneComputers.invitationReplaced(old, List.of()));
        assertFalse(PhoneComputers.invitationReplaced(old, List.of(old, other, lan)));
        assertTrue(PhoneComputers.invitationReplaced(old, List.of(other, fresh)));
    }

    @Test public void missingInvitationRetriesOnceWithSameIdentityAndSavedWan() {
        var old = new SupportClient.Peer("PC", "", 45832, "A1".repeat(32), "1111111111111111", "pc.example", 55001);
        var other = new SupportClient.Peer("PC", "", 45832, "B2".repeat(32), "2222222222222222", "", 45832);
        var fresh = new SupportClient.Peer("Renamed", "", 45832, old.fingerprint(), "3333333333333333", "", 45832);
        var scans = List.of(new SupportClient.Discovery(List.of(old, other, fresh), "")).iterator();
        var attempts = new java.util.ArrayList<SupportClient.Peer>();
        assertThrows(DesktopTransport.MissingInvitation.class, () -> PhoneComputers.pair(old, "", scans::next, target -> {
            attempts.add(target);
            throw new DesktopTransport.MissingInvitation();
        }));
        assertEquals(List.of(old, fresh.withWan(old.wanHost(), old.wanPort())), attempts);
    }

    @Test public void manualPairingAndOtherFailuresNeverTriggerDiscovery() {
        var pinned = new SupportClient.Peer("PC", "", 45832, "A1".repeat(32), "1111111111111111", "", 45832);
        var manual = pinned.paired("", "");
        java.util.concurrent.Callable<SupportClient.Discovery> noScan = () -> { throw new AssertionError("Unexpected scan"); };
        PhoneComputers.PairAttempt missing = peer -> { throw new DesktopTransport.MissingInvitation(); };
        assertThrows(DesktopTransport.MissingInvitation.class, () -> PhoneComputers.pair(manual, "", noScan, missing));
        assertThrows(DesktopTransport.MissingInvitation.class, () -> PhoneComputers.pair(pinned, "123456", noScan, missing));
        var failure = new java.io.IOException("Not a 404");
        assertSame(failure, assertThrows(java.io.IOException.class, () ->
                PhoneComputers.pair(pinned, "", noScan, peer -> { throw failure; })));
    }

    @Test public void discoveryAfterEndWaitsForTheNewInvitationButCanStillReportOffline() throws Exception {
        var ended = new SupportClient.Peer("PC", "", 45832, "A1".repeat(32), "1111111111111111", "", 45832);
        var fresh = new SupportClient.Peer("PC", "", 45832, ended.fingerprint(), "2222222222222222", "", 45832);
        var empty = new SupportClient.Discovery(List.of(), "");
        var stale = new SupportClient.Discovery(List.of(ended), "");
        var online = new SupportClient.Discovery(List.of(fresh), "");

        for (var first : List.of(empty, stale)) {
            var scans = List.of(first, online).iterator();
            assertEquals(online, PhoneComputers.discoverAfterEnd(ended, scans::next));
        }
        assertEquals(online, PhoneComputers.discoverAfterEnd(ended, List.of(online).iterator()::next));
        assertEquals(empty, PhoneComputers.discoverAfterEnd(null, List.of(empty).iterator()::next));
        var missing = Collections.nCopies(10, empty).iterator();
        assertTrue(PhoneComputers.discoverAfterEnd(ended, missing::next).peers().isEmpty());
    }

    @Test public void importedComputersStayListedAndUseFreshDiscoveryForTheSameIdentity() throws Exception {
        String pin = "A1".repeat(32);
        var saved = PhoneComputers.read(new JSONArray().put(Wire.json("name", "Fixture PC", "fingerprint", pin.toLowerCase(java.util.Locale.ROOT),
                "host", "192.0.2.12", "port", 45832, "invitation", "1111111111111111", "wanHost", "fixture.example", "wanPort", 45833,
                "wake", Wire.json("macAddress", "001122334455", "destination", "", "port", 9))));

        var offline = PhoneComputers.merge(saved, List.of(), Set.of()).get(0);
        assertFalse(offline.online());
        assertEquals(9, offline.wake().port());
        assertEquals("Fixture PC", offline.peer().name());

        var live = new SupportClient.Peer("Fixture PC", "192.0.2.20", 45832, pin, "2222222222222222", "", 45832);
        var list = PhoneComputers.merge(saved, List.of(live), Set.of());
        assertEquals(1, list.size());
        assertTrue(list.get(0).online());
        assertEquals(live.invitation(), list.get(0).peer().invitation());
        assertEquals("fixture.example", list.get(0).peer().wanHost());
        assertTrue(PhoneComputers.read(null).isEmpty());
    }

    @Test public void removedIdentityStaysOutWhenImportedOrRediscoveredAtANewAddress() {
        var old = new SupportClient.Peer("Fixture PC", "192.0.2.12", 45832, "A1".repeat(32), "", "", 45832);
        var other = new SupportClient.Peer("Fixture PC", "192.0.2.15", 45832, "B2".repeat(32), "", "", 45832);
        var saved = List.of(new PhoneComputers.Saved(old, null));
        var rediscovered = new SupportClient.Peer("Renamed PC", "192.0.2.20", 45832, old.fingerprint(), "", "", 45832);
        var removed = Set.of(old.fingerprint());

        assertTrue(PhoneComputers.merge(saved, List.of(), removed).isEmpty());
        var refreshed = PhoneComputers.merge(saved, List.of(rediscovered, other), removed);
        assertEquals(1, refreshed.size());
        assertEquals(other, refreshed.get(0).peer());
        assertTrue(PhoneComputers.merge(List.of(), List.of(rediscovered), removed).isEmpty());
    }
}
