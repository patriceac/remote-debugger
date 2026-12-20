package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.json.JSONException;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.concurrent.Callable;

final class PhoneComputers {
    record Wake(String macAddress, String destination, int port) {}
    record Saved(SupportClient.Peer peer, Wake wake) {}
    record Item(SupportClient.Peer peer, Wake wake, boolean online) {}

    static List<Saved> read(JSONArray rows) throws IOException, JSONException {
        if (rows == null) return List.of();
        var saved = new LinkedHashMap<String, Saved>();
        for (int i = 0; i < rows.length(); i++) {
            var data = rows.getJSONObject(i);
            var peer = SupportClient.Peer.from(data);
            String name = SupportClient.name(peer.name());
            String fingerprint = peer.fingerprint().toUpperCase(Locale.ROOT);
            if (name.isEmpty() || !Wire.hashValue(fingerprint))
                throw new UiError.Io(R.string.access_file_invalid_device);
            address(peer.host(), peer.port());
            address(peer.wanHost(), peer.wanPort());
            var endpoint = new SupportClient.Peer(name, peer.host(), peer.port(), fingerprint,
                    SupportClient.invitation(peer.invitation()), peer.wanHost(), peer.wanPort(), peer.platform());
            var wake = data.optJSONObject("wake");
            saved.put(fingerprint, new Saved(endpoint, wake == null ? null : new Wake(
                    wake.getString("macAddress"), wake.getString("destination"), wake.getInt("port"))));
        }
        return List.copyOf(saved.values());
    }

    private static void address(String host, int port) {
        if (!host.isEmpty()) SupportClient.Address.parse(host + ":" + port);
    }

    static SupportClient.Peer withSavedWan(SupportClient.Peer live, SupportClient.Peer saved) {
        return live.wanHost().isEmpty() ? live.withWan(saved.wanHost(), saved.wanPort()) : live;
    }

    static List<Saved> remember(List<Saved> computers, SupportClient.Peer paired) {
        if (PhoneReceiver.PLATFORM.equals(paired.platform()) || SupportClient.name(paired.name()).isEmpty() ||
                !Wire.hashValue(paired.fingerprint()) ||
                computers.stream().anyMatch(pc -> pc.peer().fingerprint().equals(paired.fingerprint()))) return computers;
        var result = new ArrayList<>(computers);
        result.add(new Saved(paired, null));
        return List.copyOf(result);
    }

    private static boolean replacesInvitation(SupportClient.Peer current, SupportClient.Peer peer) {
        return !current.invitation().isEmpty() && current.fingerprint().equals(peer.fingerprint())
                && !peer.invitation().isEmpty() && !current.invitation().equals(peer.invitation());
    }

    static boolean invitationReplaced(SupportClient.Peer current, List<SupportClient.Peer> discovered) {
        return discovered.stream().anyMatch(peer -> replacesInvitation(current, peer));
    }

    interface PairAttempt { SupportClient.Session open(SupportClient.Peer peer) throws Exception; }

    static SupportClient.Session pair(SupportClient.Peer peer, String code, Callable<SupportClient.Discovery> scan,
                                      PairAttempt attempt) throws Exception {
        try { return attempt.open(peer); }
        catch (DesktopTransport.MissingInvitation missing) {
            // Windows can restart between the last device scan and the tap. Retry only a pre-pairing 404.
            if (!code.isEmpty() || peer.invitation().isEmpty() || !Wire.hashValue(peer.fingerprint())) throw missing;
            for (var live : scan.call().peers())
                if (replacesInvitation(peer, live)) return attempt.open(withSavedWan(live, peer));
            throw missing;
        }
    }

    static boolean readyAfterEnd(SupportClient.Peer ended, List<SupportClient.Peer> discovered) {
        if (!ended.invitation().isEmpty()) return invitationReplaced(ended, discovered);
        return discovered.stream().anyMatch(peer -> peer.fingerprint().equals(ended.fingerprint()));
    }

    static SupportClient.Discovery discoverAfterEnd(SupportClient.Peer ended, Callable<SupportClient.Discovery> scan) throws Exception {
        var result = scan.call();
        // On cellular a scan can return before Windows publishes its replacement invitation.
        for (int retry = 0; ended != null && retry < 2 && !readyAfterEnd(ended, result.peers()); retry++) {
            Thread.sleep(250L << retry);
            result = scan.call();
        }
        return result;
    }

    static List<Item> merge(List<Saved> saved, List<SupportClient.Peer> discovered, Set<String> removed) {
        var live = new LinkedHashMap<String, SupportClient.Peer>();
        for (var peer : discovered) live.put(peer.fingerprint(), peer);
        var result = new ArrayList<Item>();
        for (var computer : saved) {
            var peer = live.remove(computer.peer().fingerprint());
            boolean online = peer != null;
            result.add(new Item(online ? withSavedWan(peer, computer.peer()) : computer.peer(), computer.wake(), online));
        }
        for (var peer : live.values()) result.add(new Item(peer, null, true));
        result.removeIf(item -> removed.contains(item.peer().fingerprint()));
        result.sort(Comparator.comparing(Item::online).reversed().thenComparing(item -> item.peer().name(), String.CASE_INSENSITIVE_ORDER));
        return result;
    }
}
