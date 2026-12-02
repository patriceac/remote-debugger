package com.patrice.remotedebugger;

import android.content.Context;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.Closeable;
import java.io.FileInputStream;
import java.io.IOException;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.NetworkInterface;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.security.DigestInputStream;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.UUID;
import java.util.concurrent.CompletableFuture;

final class SupportClient {
    private static final String DISCOVERY = "REMOTEDEBUGGER_DISCOVER_V2";
    private static final int DISCOVERY_PORT = 45833;
    static final int DEFAULT_PORT = 45832;
    private final PhoneAccess.Identity identity;
    private final DesktopTransport transport;
    private final ConnectivityManager networks;
    private final String binary;

    record Peer(String name, String host, int port, String fingerprint, String invitation, String wanHost, int wanPort, String platform) {
        Peer(String name, String host, int port, String fingerprint, String invitation, String wanHost, int wanPort) {
            this(name, host, port, fingerprint, invitation, wanHost, wanPort, "");
        }
        String route() { return !host.isEmpty() ? "Local network" : !wanHost.isEmpty() ? "Direct address · Private relay" : "Private relay"; }
        JSONObject json() { return Wire.json("name", name, "host", host, "port", port, "fingerprint", fingerprint, "invitation", invitation,
                "wanHost", wanHost, "wanPort", wanPort, "platform", platform); }
        static Peer from(JSONObject data) {
            return new Peer(data.optString("name"), data.optString("host"), data.optInt("port", DEFAULT_PORT), data.optString("fingerprint"),
                    data.optString("invitation"), data.optString("wanHost"), data.optInt("wanPort", DEFAULT_PORT), data.optString("platform"));
        }
        Peer paired(String fingerprint, String platform) { return new Peer(name, host, port, fingerprint, invitation, wanHost, wanPort, platform); }
        Peer withWan(String host, int port) { return new Peer(name, this.host, this.port, fingerprint, invitation, host, port, platform); }
    }

    record Discovery(List<Peer> peers, String notice) {}
    record Address(String host, int port) {
        static Address parse(String raw) {
            String[] parts = raw.trim().split(":", -1);
            if (parts.length > 2 || parts[0].length() > 253 ||
                    !parts[0].matches("(?i)[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?"))
                throw new IllegalArgumentException("Enter a Windows hostname or IPv4 address.");
            int port;
            try { port = parts.length == 2 ? Integer.parseInt(parts[1]) : DEFAULT_PORT; }
            catch (NumberFormatException e) { throw new IllegalArgumentException("Enter a valid TCP port."); }
            if (port < 1 || port > 65535) throw new IllegalArgumentException("Enter a valid TCP port.");
            return new Address(parts[0], port);
        }
    }

    record Geometry(int x, int y, int width, int height, String layout) {
        static Geometry parse(JSONObject value) throws IOException {
            if (value == null || value.optInt("width") <= 0 || value.optInt("height") <= 0 || value.optString("layoutId").isEmpty())
                throw new IOException("The remote device did not provide its display layout.");
            return new Geometry(value.optInt("x"), value.optInt("y"), value.optInt("width"), value.optInt("height"), value.optString("layoutId"));
        }
    }

    final class Session {
        private final Peer peer;
        private final String token;
        private final java.util.concurrent.ConcurrentHashMap<String, Long> cooldown = new java.util.concurrent.ConcurrentHashMap<>();
        final Rpc heartbeat = new Rpc("session.heartbeat");
        final Rpc input = new Rpc("ui.input.open");
        volatile String activeRoute = "";

        Session(Peer peer, String token) { this.peer = peer; this.token = token; }
        Peer peer() { return peer; }

        Object call(String operation, JSONObject args) throws Exception {
            try (var connection = open()) { return exchange(connection, operation, args, token, 20).data(); }
        }

        Reply request(DesktopTransport.Channel channel, String operation, JSONObject args, int seconds) throws Exception {
            return exchange(channel, operation, args, token, seconds);
        }

        JSONObject saved() { return Wire.json("peer", peer.json(), "token", token, "binary", binary); }

        DesktopTransport.Channel open() throws Exception {
            return openRoute(peer, cooldown, name -> activeRoute = name).channel();
        }

        void pause() { input.close(); heartbeat.close(); }

        void stream(Task task, int monitor, boolean economy, ScreenSink sink) throws Exception {
            var connection = open();
            try (connection) {
                task.attach(connection);
                boolean low = economy && activeRoute.equals("Private relay");
                var accepted = Wire.object(request(connection, "screen.stream", Wire.json("codec", "auto", "h264", false,
                        "fps", low ? 3 : 24, "maxWidth", low ? 1280 : 1920, "monitor", monitor, "quality", low ? 68 : 82), 300).data());
                if (!"stream_started".equals(accepted.optString("type")) || !"jpeg".equals(accepted.optString("codec")))
                    throw new IOException("The remote device could not start a compatible screen stream.");
                connection.timeout(12000);
                Geometry layout = Geometry.parse(accepted.optJSONObject("geometry"));
                while (!task.cancelled) {
                    Wire.Packet packet = Wire.readPacket(connection.input);
                    if (packet.kind() == 3) {
                        JSONObject control = new JSONObject(new String(packet.payload(), StandardCharsets.UTF_8));
                        layout = screenControl(control, layout);
                    } else if (packet.kind() != 1) throw new IOException("Unsupported screen format.");
                    Wire.write(connection.output, Wire.json("sequence", packet.sequence()));
                    if (packet.kind() == 1) sink.frame(packet.payload(), layout);
                }
            } finally { task.detach(connection); }
        }

        final class Rpc implements Closeable {
            private final String opener;
            private volatile DesktopTransport.Channel channel;
            private volatile int generation;
            Rpc(String opener) { this.opener = opener; }

            synchronized Object call(String operation, JSONObject args) throws Exception {
                int current = generation;
                try {
                    if (channel == null) {
                        var next = open();
                        channel = next;
                        if (current != generation) throw new IOException("This support view is paused.");
                        var started = request(next, opener, opener.equals("session.heartbeat") ? Wire.json("keepAlive", true) : Wire.json(), 10);
                        if (opener.equals(operation)) return started.data();
                    }
                    var active = channel;
                    if (active == null) throw new IOException("This support view is paused.");
                    return request(active, operation, args, 10).data();
                } catch (Exception e) { close(); throw e; }
            }

            @Override public void close() {
                generation++;
                var previous = channel;
                channel = null;
                DesktopTransport.close(previous);
            }
        }
    }

    static Geometry screenControl(JSONObject control, Geometry layout) throws IOException {
        return switch (control.optString("type")) {
            case PhoneReceiver.SESSION_ENDED -> throw new Rejected(PhoneReceiver.SESSION_ENDED, control.optString("message"));
            case "stream_error" -> throw new IOException(control.optString("message", "The Windows screen is unavailable."));
            case "stream_geometry" -> Geometry.parse(control.optJSONObject("geometry"));
            default -> layout;
        };
    }

    interface ScreenSink { void frame(byte[] jpeg, Geometry geometry); }
    static final class Task implements Closeable {
        volatile boolean cancelled;
        private Closeable channel;
        synchronized void attach(Closeable connection) throws IOException {
            if (cancelled) throw new IOException("Cancelled.");
            channel = connection;
        }
        synchronized void detach(Closeable connection) { if (channel == connection) channel = null; }
        void check() throws IOException { if (cancelled) throw new IOException("Cancelled."); }
        @Override public synchronized void close() {
            cancelled = true;
            DesktopTransport.close(channel);
            channel = null;
        }
    }

    static final class Rejected extends IOException {
        final String code;
        Rejected(String code, String message) { super(message); this.code = code; }
    }

    private record Route(DesktopTransport.Channel channel, String name) {}
    record Reply(String id, Object data) {}

    SupportClient(Context context, PhoneAccess.Identity identity) throws Exception {
        this.identity = identity;
        transport = new DesktopTransport(identity);
        networks = context.getSystemService(ConnectivityManager.class);
        var digest = MessageDigest.getInstance("SHA-256");
        try (var src = new DigestInputStream(new FileInputStream(context.getApplicationInfo().sourceDir), digest)) {
            byte[] buffer = new byte[65536];
            while (src.read(buffer) != -1) { /* Hash the installed APK. */ }
        }
        binary = Wire.hex(digest.digest());
    }

    Session restore(byte[] saved) throws Exception {
        if (saved == null) return null;
        try {
            var data = new JSONObject(new String(saved, StandardCharsets.UTF_8));
            Peer peer = Peer.from(data.getJSONObject("peer"));
            if (!binary.equals(data.optString("binary")) || !Wire.hashValue(data.optString("token")) || !Wire.hashValue(peer.fingerprint()))
                return null;
            return new Session(peer, data.getString("token"));
        } finally { Arrays.fill(saved, (byte) 0); }
    }

    Session pair(Peer peer, String code) throws Exception {
        String secret = !peer.invitation().isEmpty() && identity.relay() != null ? identity.relay().secret(peer.invitation()) : code;
        if (secret == null || (!secret.matches("[0-9]{6}") && !Wire.hashValue(secret)))
            throw new IllegalArgumentException("Enter the six-digit code shown on the Windows device.");
        Route opened = openRoute(peer, new java.util.HashMap<>(), name -> {});
        String phase = "the initial pairing request";
        try (var channel = opened.channel(); var exchange = new PairExchange(secret, channel.fingerprint, binary)) {
            channel.timeout(12000);
            var first = exchange(channel, "pair.v2", Wire.json("protocol", PairExchange.PROTOCOL, "binarySha256", binary,
                    "controllerName", PhoneReceiveService.deviceName(), "round", exchange.round1()), "", 30);
            phase = "pairing challenge validation";
            exchange.accept1(Wire.object(first.data()));
            Wire.write(channel.output, exchange.round2());
            exchange.accept2(Wire.object(Wire.read(channel.input)));
            phase = "pairing code confirmation";
            Wire.write(channel.output, exchange.round3());
            exchange.accept3(Wire.object(Wire.read(channel.input)));
            Wire.write(channel.output, Wire.json("proof", exchange.proof("controller", "")));
            phase = "session authorization";
            if (PhoneReceiver.PLATFORM.equals(peer.platform())) channel.timeout(60000);
            var grant = Wire.object(readReply(channel, first.id()).data());
            String token = grant.optString("token");
            if (!exchange.verifies(grant.optString("proof"), token)) throw new IOException("The remote device could not verify the pairing code or private access.");
            Session session = new Session(peer.paired(channel.fingerprint, grant.optString("platform")), token);
            session.activeRoute = opened.name();
            if (PhoneReceiver.PLATFORM.equals(session.peer.platform()) && "Private relay".equals(opened.name()) && peer.wanHost().isEmpty())
                session = discoverPhoneWan(session, token);
            return session;
        } catch (java.io.EOFException | javax.net.ssl.SSLException e) {
            throw new IOException("The remote device closed the connection during " + phase + ". Verify that support is enabled and the remote device is running a compatible release.", e);
        }
    }

    private Session discoverPhoneWan(Session session, String token) {
        try {
            var wan = Wire.object(session.call("connection.candidates", Wire.json())).optJSONObject("wan");
            if (wan == null) return session;
            String host = wan.optString("host");
            int port = wan.optInt("port");
            if (!PhoneRelay.publicIpv4(host) || port < 1 || port > 65535) return session;
            var direct = new Session(session.peer.withWan(host, port), token);
            direct.call("status", Wire.json());
            return direct;
        } catch (Exception unavailable) { return session; }
    }

    private Reply exchange(DesktopTransport.Channel channel, String operation, JSONObject args, String token, int seconds) throws Exception {
        String id = UUID.randomUUID().toString();
        Wire.write(channel.output, Wire.json("id", id, "token", token, "operation", operation, "args", args,
                "timeoutSeconds", seconds, "binarySha256", binary));
        return readReply(channel, id);
    }

    static Reply readReply(DesktopTransport.Channel channel, String id) throws Exception {
        JSONObject reply = Wire.object(Wire.read(channel.input));
        if (!id.equals(reply.optString("id"))) throw new IOException("The remote device returned an unexpected response ID.");
        if (!reply.optBoolean("ok")) throw new Rejected(reply.optString("error"), reply.optString("message", "The remote device rejected this request."));
        return new Reply(id, reply.opt("data"));
    }

    private Route openRoute(Peer peer, java.util.Map<String, Long> cooldown, java.util.function.Consumer<String> selected) throws Exception {
        Exception failure = null;
        Network lan = localNetwork();
        var candidates = new ArrayList<Address>();
        if (!peer.host().isEmpty()) candidates.add(new Address(peer.host(), peer.port()));
        if (!peer.wanHost().isEmpty()) {
            Address wan = new Address(peer.wanHost(), peer.wanPort());
            if (!candidates.contains(wan)) candidates.add(wan);
        }
        if (!peer.invitation().isEmpty() && identity.relay() != null) candidates.add(new Address("", 443));
        long start = System.nanoTime();
        for (Address candidate : candidates) {
            String key = candidate.host() + ":" + candidate.port();
            if (candidates.size() > 1 && cooldown.getOrDefault(key, 0L) > start) continue;
            try {
                boolean local = !peer.host().isEmpty() && candidate.host().equals(peer.host()) &&
                        candidate.port() == peer.port() && !candidate.host().startsWith("127.") && !"localhost".equals(candidate.host());
                var channel = transport.open(candidate.host(), candidate.port(), peer.invitation(), peer.fingerprint(), local ? lan : null);
                String name = candidate.host().isEmpty() ? "Private relay" : local ? "Local network" : "Direct address";
                selected.accept(name);
                return new Route(channel, name);
            } catch (IOException e) {
                failure = e;
                if (!candidate.host().isEmpty()) cooldown.put(key, System.nanoTime() + java.util.concurrent.TimeUnit.SECONDS.toNanos(20));
            }
        }
        if (failure != null) throw failure;
        throw new IOException("No connection route is available.");
    }

    Discovery discover() throws Exception {
        var relay = CompletableFuture.supplyAsync(() -> {
            var peers = new ArrayList<Peer>();
            String notice = "";
            try {
                JSONArray list = transport.relayPeers();
                for (int i = 0; i < list.length(); i++) {
                    JSONObject data = list.getJSONObject(i);
                    String fingerprint = data.optString("fingerprint").toUpperCase(Locale.ROOT);
                    String name = name(data.optString("name"));
                    String id = invitation(data.optString("id"));
                    if (!name.isEmpty() && !id.isEmpty() && Wire.hashValue(fingerprint))
                        peers.add(new Peer(name, "", DEFAULT_PORT, fingerprint, id, "", DEFAULT_PORT,
                                name.endsWith(PhoneReceiver.RELAY_NAME_SUFFIX) ? PhoneReceiver.PLATFORM : ""));
                }
            } catch (Exception e) { notice = e.getMessage() == null ? "Private relay is offline." : e.getMessage(); }
            return new Discovery(peers, notice);
        });
        List<Peer> local;
        try { local = lanPeers(); } catch (IOException e) { local = List.of(); }
        Discovery remote = relay.get();
        var merged = new LinkedHashMap<String, Peer>();
        for (Peer peer : local) merged.put(peer.fingerprint(), peer);
        for (Peer peer : remote.peers()) merged.merge(peer.fingerprint(), peer, (direct, fallback) ->
                new Peer(direct.name(), direct.host(), direct.port(), direct.fingerprint(), fallback.invitation(), "", DEFAULT_PORT, direct.platform()));
        var sorted = new ArrayList<>(merged.values());
        sorted.sort(Comparator.comparing(Peer::name, String.CASE_INSENSITIVE_ORDER));
        return new Discovery(sorted, remote.notice());
    }

    private List<Peer> lanPeers() throws Exception {
        String identityHash = Wire.hash(DISCOVERY);
        Network network = localNetwork();
        try (var socket = new DatagramSocket(null)) {
            socket.bind(new InetSocketAddress(0));
            if (network != null) network.bindSocket(socket);
            socket.setBroadcast(true);
            byte[] query = Wire.utf8(DISCOVERY);
            for (InetAddress destination : broadcasts(network))
                try { socket.send(new DatagramPacket(query, query.length, destination, DISCOVERY_PORT)); }
                catch (IOException ignored) {}

            var peers = new LinkedHashMap<String, Peer>();
            var challenges = new LinkedHashMap<InetSocketAddress, String>();
            long until = System.nanoTime() + java.util.concurrent.TimeUnit.MILLISECONDS.toNanos(2400);
            while (System.nanoTime() < until) {
                socket.setSoTimeout((int) Math.max(1, java.util.concurrent.TimeUnit.NANOSECONDS.toMillis(until - System.nanoTime())));
                var answer = new DatagramPacket(new byte[2049], 2049);
                try { socket.receive(answer); } catch (SocketTimeoutException done) { break; }
                if (answer.getLength() > 2048) continue;
                var endpoint = (InetSocketAddress) answer.getSocketAddress();
                if (endpoint.getPort() != DISCOVERY_PORT) continue;
                try {
                    var message = new JSONObject(new String(answer.getData(), 0, answer.getLength(), StandardCharsets.UTF_8));
                    String nonce = message.optString("nonce");
                    JSONObject info = message.optJSONObject("peer");
                    if (info == null) {
                        if (!Wire.hashValue(nonce) || challenges.size() >= 32 || challenges.containsKey(endpoint)) continue;
                        challenges.put(endpoint, nonce);
                        var proof = Wire.json("nonce", nonce, "binary", binary, "proof", identity.sign(nonce, identityHash, "support.discover", binary),
                                "mobile", identity.credential());
                        byte[] bytes = Wire.utf8(proof.toString());
                        socket.send(new DatagramPacket(bytes, bytes.length, endpoint));
                    } else if (!nonce.isEmpty() && nonce.equals(challenges.remove(endpoint))) {
                        String fp = info.optString("fingerprint").toUpperCase(Locale.ROOT);
                        String name = name(info.optString("name"));
                        int port = info.optInt("port");
                        if (!Wire.hashValue(fp) || name.isEmpty() || port < 1 || port > 65535) continue;
                        peers.put(fp, new Peer(name, endpoint.getAddress().getHostAddress(), port, fp,
                                invitation(info.optString("supportId")), "", DEFAULT_PORT, info.optString("platform")));
                    }
                } catch (org.json.JSONException | IllegalArgumentException ignored) {}
            }
            return new ArrayList<>(peers.values());
        }
    }

    private Network localNetwork() {
        if (networks == null) return null;
        for (Network network : networks.getAllNetworks()) {
            var caps = networks.getNetworkCapabilities(network);
            if (caps != null && (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) || caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)))
                return network;
        }
        return null;
    }

    private List<InetAddress> broadcasts(Network network) throws IOException {
        var addresses = new ArrayList<InetAddress>();
        addresses.add(InetAddress.getByName("255.255.255.255"));
        var properties = networks == null || network == null ? null : networks.getLinkProperties(network);
        if (properties != null && properties.getInterfaceName() != null) {
            var nic = NetworkInterface.getByName(properties.getInterfaceName());
            if (nic != null) for (var address : nic.getInterfaceAddresses())
                if (address.getBroadcast() != null && !addresses.contains(address.getBroadcast())) addresses.add(address.getBroadcast());
        }
        return addresses;
    }

    void wake(String mac, String destination, int port) throws Exception {
        if (!mac.matches("(?i)([a-f0-9]{2}[:-]){5}[a-f0-9]{2}|[a-f0-9]{12}") || port < 1 || port > 65535)
            throw new IllegalArgumentException("Enter a MAC address and a valid UDP port.");
        byte[] address = Wire.unhex(mac.replace(":", "").replace("-", ""));
        byte[] packet = new byte[102];
        Arrays.fill(packet, 0, 6, (byte) 255);
        for (int i = 6; i < packet.length; i += 6) System.arraycopy(address, 0, packet, i, 6);
        Network network = localNetwork();
        try (var socket = new DatagramSocket(null)) {
            socket.bind(new InetSocketAddress(0));
            if (network != null && destination.isBlank()) network.bindSocket(socket);
            socket.setBroadcast(true);
            List<InetAddress> destinations = destination.isBlank() ? broadcasts(network) : List.of(InetAddress.getByName(Address.parse(destination).host()));
            for (InetAddress target : destinations) socket.send(new DatagramPacket(packet, packet.length, target, port));
        }
    }

    static String invitation(String value) {
        String id = value.trim().replace("-", "").toUpperCase(Locale.ROOT);
        if (id.startsWith("RD")) id = id.substring(2);
        return id.matches("[0-9A-F]{16}") ? id : "";
    }

    static String name(String value) {
        return value.length() > 128 || value.chars().anyMatch(Character::isISOControl) ? "" : value.trim();
    }
}
