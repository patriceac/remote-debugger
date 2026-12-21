package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.json.JSONObject;
import org.junit.Test;

import java.util.Collections;
import java.util.List;

import static org.junit.Assert.*;

public class PhoneComputersTest {
    @Test public void sharedHistoryKeepsLocalRoutesAndWakeButOnlyDiscoveryMakesADeviceOnline() throws Exception {
        var pc = new SupportClient.Peer("Old PC", "192.0.2.12", 45832, "A1".repeat(32), "", "pc.example", 55001);
        var wake = new PhoneComputers.Wake("001122334455", "192.0.2.255", 9);
        var enrollment = List.of(new PhoneComputers.Saved(pc, wake));
        var phone = new SupportClient.Peer("Yolande", "", 45832, "B2".repeat(32), "1111111111111111", "", 45832, "android");
        var self = phone.paired("C3".repeat(32), "android");
        var shared = PhoneComputers.rosterResponse(Wire.json("devices", new JSONArray()
                .put(Wire.json("fingerprint", pc.fingerprint(), "name", "Renamed PC", "platform", "windows"))
                .put(Wire.json("fingerprint", phone.fingerprint(), "name", "Yolande (Android)", "platform", "android"))
                .put(Wire.json("fingerprint", self.fingerprint(), "name", "Self", "platform", "android"))
                .put(Wire.json("fingerprint", "D4".repeat(32), "name", "Alpha", "platform", "windows", "host", "untrusted"))),
                self.fingerprint());
        var cached = PhoneComputers.read(PhoneComputers.store(enrollment));
        var restored = PhoneComputers.restore(enrollment, cached, self.fingerprint());
        assertEquals(wake, restored.get(0).wake());
        var stale = new SupportClient.Peer("Old name", "", 45832, phone.fingerprint(), phone.invitation(), "", 45832);
        var list = PhoneComputers.merge(restored, List.of(stale, self), shared);
        assertEquals(3, list.size());
        assertEquals("Alpha", list.get(0).peer().name());
        assertFalse(PhoneComputers.hasRoute(list.get(0).peer()));
        assertEquals("Renamed PC", list.get(1).peer().name());
        assertEquals(pc.host(), list.get(1).peer().host());
        assertEquals(pc.wanHost(), list.get(1).peer().wanHost());
        assertFalse(list.get(1).online());
        assertEquals(phone, list.get(2).peer());
        assertTrue(list.get(2).online());
        assertFalse(PhoneComputers.merge(restored, List.of(), shared).get(2).online());
        assertEquals(phone, PhoneComputers.remember(restored, phone).get(1).peer());
    }

    @Test public void rosterOnlyReportsLiveMetadataAndNeverUsesAManualSupportId() throws Exception {
        var phone = new SupportClient.Peer("Yolande (Android)", "192.0.2.12", 45832, "ab".repeat(32),
                "1111111111111111", "secret.example", 55001, "android");
        var manual = new SupportClient.Peer("RD-1111-1111-1111-1111", "", 45832, "C3".repeat(32), phone.invitation(), "", 45832);
        var request = PhoneComputers.rosterRequest(List.of(phone, manual));
        assertEquals(1, request.length());
        var observed = request.getJSONArray("observed");
        assertEquals(1, observed.length());
        var row = observed.getJSONObject(0);
        assertEquals(3, row.length());
        assertEquals("AB".repeat(32), row.getString("fingerprint"));
        assertEquals("Yolande", row.getString("name"));
        assertEquals("android", row.getString("platform"));
        assertEquals("{}", PhoneComputers.rosterRequest(List.of()).toString());
        assertEquals("PC-LAB", PhoneComputers.rosterRow(manual, "PC-LAB").getString("name"));
    }

    @Test public void pairedPcMissingFromEnrollmentSurvivesRelayRotationAndRestart() throws Exception {
        var pc = new SupportClient.Peer("PC-PATRICE", "", 45832, "A1".repeat(32), "1111111111111111", "pc.example", 55001);
        var saved = PhoneComputers.remember(List.of(), pc);
        var restored = PhoneComputers.read(new JSONArray().put(saved.get(0).peer().json()));
        assertFalse(PhoneComputers.merge(restored, List.of(), List.of(pc)).get(0).online());
        var fresh = new SupportClient.Peer(pc.name(), "", 45832, pc.fingerprint(), "2222222222222222", "", 45832);
        assertSame(restored, PhoneComputers.remember(restored, fresh));
        var rows = PhoneComputers.merge(restored, List.of(fresh), List.of(pc));
        assertEquals(1, rows.size());
        assertEquals(fresh.invitation(), rows.get(0).peer().invitation());
        assertEquals(55001, rows.get(0).peer().wanPort());
        assertTrue(PhoneComputers.merge(restored, List.of(fresh), List.of()).isEmpty());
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

        var members = List.of(saved.get(0).peer());
        var offline = PhoneComputers.merge(saved, List.of(), members).get(0);
        assertFalse(offline.online());
        assertEquals(9, offline.wake().port());
        assertEquals("Fixture PC", offline.peer().name());

        var live = new SupportClient.Peer("Fixture PC", "192.0.2.20", 45832, pin, "2222222222222222", "", 45832);
        var list = PhoneComputers.merge(saved, List.of(live), members);
        assertEquals(1, list.size());
        assertTrue(list.get(0).online());
        assertEquals(live.invitation(), list.get(0).peer().invitation());
        assertEquals("fixture.example", list.get(0).peer().wanHost());
        assertTrue(PhoneComputers.read(null).isEmpty());
    }

    @Test public void authoritativeDeletionSurvivesEmptyRosterRestartAndLiveRediscovery() throws Exception {
        var old = new SupportClient.Peer("Fixture PC", "192.0.2.12", 45832, "A1".repeat(32), "", "", 45832);
        var other = new SupportClient.Peer("Fixture PC", "192.0.2.15", 45832, "B2".repeat(32), "", "", 45832);
        var saved = List.of(new PhoneComputers.Saved(old, null));
        var restored = PhoneComputers.restore(saved, PhoneComputers.read(PhoneComputers.store(saved)), "");
        var rediscovered = new SupportClient.Peer("Renamed PC", "192.0.2.20", 45832, old.fingerprint(), "", "", 45832);
        var empty = PhoneComputers.rosterResponse(Wire.json("devices", new JSONArray()), "");
        assertTrue(PhoneComputers.merge(restored, List.of(rediscovered), empty).isEmpty());
        assertEquals(rediscovered, PhoneComputers.merge(restored, List.of(rediscovered), null).get(0).peer());
        var refreshed = PhoneComputers.merge(restored, List.of(rediscovered, other), List.of(other));
        assertEquals(1, refreshed.size());
        assertEquals(other, refreshed.get(0).peer());
        assertThrows(Exception.class, () -> PhoneComputers.rosterResponse(new JSONObject(), ""));
    }
}
