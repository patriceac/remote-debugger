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
    static JSONObject rosterRow(SupportClient.Peer peer, String machine) {
        String name = label(machine), fp = peer.fingerprint().toUpperCase(Locale.ROOT);
        if (!Wire.hashValue(fp) || name.isEmpty() || !SupportClient.invitation(name).isEmpty()) return null;
        return Wire.json("fingerprint", fp, "name", name,
                "platform", PhoneReceiver.PLATFORM.equals(peer.platform()) ? "android" : "windows");
    }

    static JSONObject rosterRequest(List<SupportClient.Peer> live) {
        var observed = new JSONArray();
        for (var peer : live) {
            var row = rosterRow(peer, peer.name());
            if (row != null) observed.put(row);
            if (observed.length() == MAX_ROSTER) break;
        }
        return observed.length() == 0 ? Wire.json() : Wire.json("observed", observed);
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

    static List<SupportClient.Peer> rosterResponse(JSONObject response, String self) throws Exception {
        var devices = response.getJSONArray("devices");
        if (devices.length() > MAX_ROSTER) throw new UiError.Io(R.string.invalid_relay_device_list);
        var result = new LinkedHashMap<String, SupportClient.Peer>();
        for (int i = 0; i < devices.length(); i++) {
            var row = devices.getJSONObject(i);
            String fp = row.getString("fingerprint").toUpperCase(Locale.ROOT);
            String name = label(row.getString("name")), platform = row.getString("platform");
            if (name.isEmpty() || !Wire.hashValue(fp) || !(platform.equals("windows") || platform.equals("android")))
                throw new UiError.Io(R.string.invalid_relay_device_list);
            if (!fp.equals(self)) result.put(fp, new SupportClient.Peer(name, "", SupportClient.DEFAULT_PORT, fp,
                    "", "", SupportClient.DEFAULT_PORT, platform));
        }
        return List.copyOf(result.values());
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

    // Only a profile with no configured relay uses local membership. An empty roster is authoritative.
    static List<Item> merge(List<Saved> saved, List<SupportClient.Peer> discovered, List<SupportClient.Peer> roster) {
        var routes = new LinkedHashMap<String, Saved>();
        var live = new LinkedHashMap<String, SupportClient.Peer>();
        for (var item : saved) routes.put(item.peer().fingerprint(), item);
        for (var peer : discovered) live.put(peer.fingerprint(), peer);
        if (roster == null) {
            var local = new LinkedHashMap<>(live);
            for (var item : saved) local.putIfAbsent(item.peer().fingerprint(), item.peer());
            roster = List.copyOf(local.values());
        }
        var result = new ArrayList<Item>();
        for (var member : roster) {
            var local = routes.get(member.fingerprint());
            var remote = live.get(member.fingerprint());
            var route = local == null ? member : local.peer();
            if (remote != null) route = withSavedWan(remote, route);
            var peer = new SupportClient.Peer(member.name(), route.host(), route.port(), member.fingerprint(),
                    route.invitation(), route.wanHost(), route.wanPort(), member.platform());
            result.add(new Item(peer, local == null ? null : local.wake(), remote != null));
        }
        result.sort(Comparator.comparing(item -> item.peer().name(), String.CASE_INSENSITIVE_ORDER));
        return result;
    }
}
