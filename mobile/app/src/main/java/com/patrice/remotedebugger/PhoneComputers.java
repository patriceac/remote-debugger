package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.concurrent.Callable;

final class PhoneComputers {
    private static final int MAX_ROSTER = 128;
    record Wake(String macAddress, String destination, int port) {}
    record Saved(SupportClient.Peer peer, Wake wake) {}
    record Item(SupportClient.Peer peer, Wake wake, boolean online) {}

    static String label(String value) {
        String name = SupportClient.name(value);
        while (name.endsWith(PhoneReceiver.RELAY_NAME_SUFFIX))
            name = name.substring(0, name.length() - PhoneReceiver.RELAY_NAME_SUFFIX.length()).trim();
        return name.codePoints().anyMatch(c -> Character.getType(c) == Character.SURROGATE ||
                c == 0x2028 || c == 0x2029 || c >= 0x202a && c <= 0x202e || c >= 0x2066 && c <= 0x2069) ? "" : name;
    }

    static boolean hasRoute(SupportClient.Peer peer) {
        return !peer.host().isEmpty() || !peer.wanHost().isEmpty() || !peer.invitation().isEmpty();
    }

    // The wire contract deliberately excludes connection addresses, invitations, WoL and credentials.
    static byte[] rosterRequest(List<Saved> saved, Set<String> removed) {
        var known = new JSONArray();
        for (var item : saved) {
            var peer = item.peer();
            String name = label(peer.name()), fp = peer.fingerprint().toUpperCase(Locale.ROOT);
            // A manual connection initially uses the typed address or support ID as its display name.
            if (!Wire.hashValue(fp) || removed.contains(fp) || name.isEmpty() || name.equalsIgnoreCase(peer.host()) ||
                    name.equalsIgnoreCase(peer.wanHost()) || !SupportClient.invitation(name).isEmpty()) continue;
            known.put(Wire.json("fingerprint", fp, "name", name,
                    "platform", PhoneReceiver.PLATFORM.equals(peer.platform()) ? "android" : "windows"));
            if (known.length() == MAX_ROSTER) break;
        }
        return Wire.utf8(Wire.json("known", known).toString());
    }

    static JSONArray store(List<Saved> computers) throws JSONException {
        var rows = new JSONArray();
        for (var item : computers) {
            var row = item.peer().json();
            var wake = item.wake();
            if (wake != null) row.put("wake", Wire.json("macAddress", wake.macAddress(),
                    "destination", wake.destination(), "port", wake.port()));
            rows.put(row);
        }
        return rows;
    }

    static List<Saved> restore(List<Saved> enrollment, List<Saved> local, String self) {
        var known = new LinkedHashMap<String, Saved>();
        for (var item : enrollment) known.put(item.peer().fingerprint(), item);
        for (var item : local) known.merge(item.peer().fingerprint(), item, (original, cached) -> {
            var latest = cached.peer();
            var route = hasRoute(original.peer()) ? withSavedWan(original.peer(), latest) : latest;
            return new Saved(new SupportClient.Peer(latest.name(), route.host(), route.port(), route.fingerprint(),
                    route.invitation(), route.wanHost(), route.wanPort(), latest.platform()),
                    original.wake() == null ? cached.wake() : original.wake());
        });
        known.remove(self);
        return List.copyOf(known.values());
    }

    static List<SupportClient.Peer> rosterResponse(JSONObject response) throws Exception {
        var devices = response.getJSONArray("devices");
        if (devices.length() > MAX_ROSTER) throw new UiError.Io(R.string.invalid_relay_device_list);
        var result = new ArrayList<SupportClient.Peer>();
        for (int i = 0; i < devices.length(); i++) {
            var row = devices.getJSONObject(i);
            String fp = row.getString("fingerprint"), name = label(row.getString("name")), platform = row.getString("platform");
            if (name.isEmpty() || !Wire.hashValue(fp) || !(platform.equals("windows") || platform.equals("android")))
                throw new UiError.Io(R.string.invalid_relay_device_list);
            result.add(new SupportClient.Peer(name, "", SupportClient.DEFAULT_PORT, fp.toUpperCase(Locale.ROOT),
                    "", "", SupportClient.DEFAULT_PORT, platform));
        }
        return result;
    }

    // The newest live name wins. Only enrollment and verified sessions supply durable routes.
    static List<Saved> history(List<Saved> saved, List<SupportClient.Peer> shared, List<SupportClient.Peer> live, String self) {
        var known = new LinkedHashMap<String, Saved>();
        for (var item : saved) if (!item.peer().fingerprint().equalsIgnoreCase(self)) known.put(item.peer().fingerprint(), item);
        for (var changes : List.of(shared, live)) for (var peer : changes) {
            String name = label(peer.name()), fp = peer.fingerprint().toUpperCase(Locale.ROOT);
            if (name.isEmpty() || !Wire.hashValue(fp) || fp.equals(self)) continue;
            var old = known.get(fp);
            var route = old == null ? new SupportClient.Peer(name, "", SupportClient.DEFAULT_PORT, fp,
                    "", "", SupportClient.DEFAULT_PORT) : old.peer();
            var current = new SupportClient.Peer(name, route.host(), route.port(), fp, route.invitation(),
                    route.wanHost(), route.wanPort(), peer.platform());
            known.put(fp, new Saved(current, old == null ? null : old.wake()));
        }
        return List.copyOf(known.values());
    }

    static List<Saved> read(JSONArray rows) throws IOException, JSONException {
        if (rows == null) return List.of();
        var saved = new LinkedHashMap<String, Saved>();
        for (int i = 0; i < rows.length(); i++) {
            var data = rows.getJSONObject(i);
            var peer = SupportClient.Peer.from(data);
            String name = label(peer.name());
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
        if (label(paired.name()).isEmpty() || !Wire.hashValue(paired.fingerprint())) return computers;
        for (int i = 0; i < computers.size(); i++) {
            var saved = computers.get(i);
            if (!saved.peer().fingerprint().equals(paired.fingerprint())) continue;
            if (hasRoute(saved.peer()) || !hasRoute(paired)) return computers;
            var updated = new ArrayList<>(computers);
            updated.set(i, new Saved(paired, saved.wake()));
            return List.copyOf(updated);
        }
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
        result.sort(Comparator.comparing(item -> item.peer().name(), String.CASE_INSENSITIVE_ORDER));
        return result;
    }
}
