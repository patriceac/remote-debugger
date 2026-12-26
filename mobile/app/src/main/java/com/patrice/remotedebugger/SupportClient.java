package com.patrice.remotedebugger;

import android.content.Context;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.os.SystemClock;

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
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.DigestInputStream;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.UUID;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;

final class SupportClient {
    private static final String DISCOVERY = "REMOTEDEBUGGER_DISCOVER_V2";
    private static final int DISCOVERY_PORT = 45833;
    static final int DEFAULT_PORT = 45832;
    private static final long RETRY_NANOS = TimeUnit.SECONDS.toNanos(20);

    private final Context context;
    private final PhoneAccess.Identity identity;
    private final PhoneAccess permissions;
    private final DesktopTransport transport;
    private final ConnectivityManager networks;
    private final String binary;
    final String ownReceiver;

    record Peer(String name, String host, int port, String fingerprint, String invitation, String wanHost, int wanPort, String platform) {
        Peer(String name, String host, int port, String fingerprint, String invitation, String wanHost, int wanPort) {
            this(name, host, port, fingerprint, invitation, wanHost, wanPort, "");
        }
        int routeLabel() {
            return !host.isEmpty() ? R.string.local_network : !wanHost.isEmpty() ? R.string.direct_address_relay : R.string.private_relay;
        }
        JSONObject json() { return Wire.json("name", name, "host", host, "port", port, "fingerprint", fingerprint, "invitation", invitation,
                "wanHost", wanHost, "wanPort", wanPort, "platform", platform); }
        static Peer from(JSONObject data) {
            return new Peer(data.optString("name"), data.optString("host"), data.optInt("port", DEFAULT_PORT), data.optString("fingerprint"),
                    data.optString("invitation"), data.optString("wanHost"), data.optInt("wanPort", DEFAULT_PORT), data.optString("platform"));
        }
        Peer paired(String fingerprint, String platform) { return new Peer(name, host, port, fingerprint, invitation, wanHost, wanPort, platform); }
        Peer withLan(Address address) { return new Peer(name, address.host(), address.port(), fingerprint, invitation, wanHost, wanPort, platform); }
        Peer withWan(String host, int port) { return new Peer(name, this.host, this.port, fingerprint, invitation, host, port, platform); }
    }

    record Discovery(List<Peer> peers, String notice) {}
    record Address(String host, int port) {
        static Address parse(String raw) {
            String[] parts = raw.trim().split(":", -1);
            if (parts.length > 2 || parts[0].length() > 253 ||
                    !parts[0].matches("(?i)[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?"))
                throw new UiError.Input(R.string.invalid_host);
            int port;
            try { port = parts.length == 2 ? Integer.parseInt(parts[1]) : DEFAULT_PORT; }
            catch (NumberFormatException e) { throw new UiError.Input(R.string.invalid_tcp_port); }
            if (port < 1 || port > 65535) throw new UiError.Input(R.string.invalid_tcp_port);
            return new Address(parts[0], port);
        }
    }

    record Geometry(int x, int y, int width, int height, String layout) {
        static Geometry parse(JSONObject value) throws IOException {
            if (value == null || value.optInt("width") <= 0 || value.optInt("height") <= 0 || value.optString("layoutId").isEmpty())
                throw new UiError.Io(R.string.missing_display_layout);
            return new Geometry(value.optInt("x"), value.optInt("y"), value.optInt("width"), value.optInt("height"), value.optString("layoutId"));
        }
    }

    final class Session {
        private final Peer peer;
        // Reported addresses can change. Keep them out of saved sessions and the device list.
        private volatile Peer routePeer;
        private volatile Address temporaryWan;
        private volatile JSONObject reportedRoutes;
        private volatile boolean relayFirst;
        private final String token;
        private volatile long permittedUntil = SystemClock.elapsedRealtime() + DeviceAccess.GRACE_MS;
        private int accessEpoch;
        private final java.util.concurrent.ConcurrentHashMap<String, Long> cooldown = new java.util.concurrent.ConcurrentHashMap<>();
        final Rpc heartbeat = new Rpc("session.heartbeat");
        final Rpc input = new Rpc("ui.input.open");
        private volatile ConnectionRoute controlRoute;

        Session(Peer peer, String token) { this.peer = routePeer = peer; this.token = token; }
        boolean permitted() { return identity.relay() == null || SystemClock.elapsedRealtime() < permittedUntil; }
        synchronized void suspendAccess() { accessEpoch++; permittedUntil = 0; }
        void confirmAccess() throws Exception {
            int epoch;
            synchronized (this) { epoch = accessEpoch; }
            try { permissions.requireAccess(identity, true, peer.fingerprint()); }
            catch (DeviceAccess.Denied denied) { suspendAccess(); throw denied; }
            synchronized (this) {
                if (epoch == accessEpoch) permittedUntil = SystemClock.elapsedRealtime() + DeviceAccess.GRACE_MS;
            }
        }

        private void requirePermission() throws IOException {
            if (!permitted()) throw new UiError.Io(R.string.relay_is_offline);
        }
        Peer peer() { return peer; }
        ConnectionRoute controlRoute() { return controlRoute; }
        boolean heartbeatSwitchPending() { return heartbeat.preferred != null; }
        void preferDirect(ConnectionRoute route) {
            relayFirst = false;
            input.preferred = heartbeat.preferred = route;
        }

        boolean lanLost(ConnectionRoute screen) {
            if (screen != ConnectionRoute.LAN && controlRoute != ConnectionRoute.LAN ||
                    peer.invitation().isEmpty() || identity.relay() == null) return false;
            temporaryWan = null;
            relayFirst = true;
            return true;
        }

        void lanAvailable(Network network, Task task) {
            if (task != null && task.channel instanceof Viewer viewer) {
                viewer.retryLan(network);
            } else if (controlRoute != ConnectionRoute.LAN) {
                CompletableFuture.runAsync(() -> {
                    var target = localPeer(network);
                    if (target == null) return;
                    try (var channel = openLan(target, network)) {
                        request(channel, "session.heartbeat", Wire.json(), 5);
                        routePeer = target;
                        preferDirect(ConnectionRoute.LAN);
                    } catch (Exception unavailable) { /* Keep the current control connection. */ }
                });
            }
        }

        private Peer localPeer(Network network) {
            var target = routePeer;
            var known = Wire.json("candidates", new JSONArray().put(Wire.json("host", target.host(), "port", target.port())));
            var address = reportedLan(peer, known, network);
            var routes = reportedRoutes;
            if (address == null && routes != null) address = reportedLan(peer, routes, network);
            return address == null ? null : peer.withLan(address);
        }

        private DesktopTransport.Channel openLan(Peer target, Network network) throws Exception {
            // A failure on cellular says nothing about reachability on the new Wi-Fi link.
            var channel = transport.open(target.host(), target.port(), peer.invitation(), peer.fingerprint(), network);
            cooldown.remove(target.host() + ":" + target.port());
            return channel;
        }

        void refreshLan(List<Peer> discovered) {
            if (controlRoute == ConnectionRoute.LAN) return;
            for (var live : discovered) {
                if (live.host().isEmpty() || !peer.fingerprint().equals(live.fingerprint())) continue;
                routePeer = peer.withLan(new Address(live.host(), live.port()));
                if (controlRoute == ConnectionRoute.RELAY) preferDirect(ConnectionRoute.LAN);
                return;
            }
        }

        Object call(String operation, JSONObject args) throws Exception {
            try (var connection = open()) { return request(connection, operation, args, 20).data(); }
        }

        Reply request(DesktopTransport.Channel channel, String operation, JSONObject args, int seconds) throws Exception {
            requirePermission();
            var reply = exchange(channel, operation, args, token, seconds);
            if ("session.heartbeat".equals(operation) && reply.data() instanceof JSONObject status) checkShutdown(status);
            return reply;
        }

        JSONObject saved() { return Wire.json("peer", peer.json(), "token", token, "binary", binary); }

        DesktopTransport.Channel open() throws Exception {
            requirePermission();
            return openRoute(routePeer, temporaryWan, cooldown, relayFirst ? RouteOrder.RELAY_FIRST : RouteOrder.DIRECT_FIRST);
        }

        void pause() { input.close(); heartbeat.close(); }

        void leave(boolean end, boolean lock, boolean supported) throws Exception {
            input.close();
            try (var live = heartbeat.take()) {
                ScreenLock.leave(live == null ? null : (operation, args) -> request(live, operation, args, 20).data(),
                        this::call, end, lock, supported);
            } finally { heartbeat.close(); }
        }

        void stream(Task task, int monitor, boolean economy, ScreenSink sink) throws Exception {
            var viewer = new Viewer(open(), monitor, sink);
            try (viewer) {
                task.attach(viewer);
                viewer.run(economy);
            } finally { task.detach(viewer); }
        }

        private final class Screen {
            final DesktopTransport.Channel connection;
            final boolean regions;
            Geometry layout;
            boolean hasFullFrame;

            Screen(DesktopTransport.Channel connection, int monitor, boolean economy) throws Exception {
                this.connection = connection;
                boolean low = economy && connection.route == ConnectionRoute.RELAY;
                boolean phone = PhoneReceiver.PLATFORM.equals(peer.platform());
                boolean mobileDesktop = !phone && connection.route == ConnectionRoute.WAN;
                var accepted = Wire.object(request(connection, "screen.stream", Wire.json("codec", "auto", "h264", false,
                        "relayEconomy", low, "fps", low ? 3 : phone ? 30 : 24, "maxWidth", low || mobileDesktop ? 1280 : 1920,
                        "monitor", monitor, "quality", mobileDesktop ? 65 : low ? 68 : 82, "jpegRegions", mobileDesktop,
                        "streamIdle", !phone), mobileDesktop ? 12 * 3600 : 300).data());
                if (!"stream_started".equals(accepted.optString("type")) || !"jpeg".equals(accepted.optString("codec")))
                    throw new UiError.Io(R.string.incompatible_screen_stream);
                connection.timeout(accepted.optBoolean("streamIdle") ? 5000 : 12000);
                regions = mobileDesktop && accepted.optBoolean("jpegRegions");
                layout = Geometry.parse(accepted.optJSONObject("geometry"));
            }

            Wire.Packet next() throws Exception {
                while (true) {
                    Wire.Packet packet = Wire.readPacket(connection.input);
                    requirePermission();
                    if (packet.kind() == 3) {
                        JSONObject control = new JSONObject(new String(packet.payload(), StandardCharsets.UTF_8));
                        layout = screenControl(control, layout);
                        if (!"stream_idle".equals(control.optString("type"))) hasFullFrame = false;
                    } else if (packet.kind() == 1) hasFullFrame = true;
                    else if (packet.kind() != 4 || !regions || !hasFullFrame) throw new UiError.Io(R.string.unsupported_screen_format);
                    Wire.write(connection.output, Wire.json("sequence", packet.sequence()));
                    // Only an idle notice following a complete image can keep the visible frame live.
                    if (packet.kind() != 3 || hasFullFrame) return packet;
                }
            }
        }

        private final class Viewer implements Closeable {
            private final DesktopTransport.Channel initial;
            private final Task probe = new Task();
            private final int monitor;
            private final Handoff<Screen> handoff;
            private long retryAt = System.nanoTime();
            private int failures;
            private boolean checking;
            private Network pendingLan;

            Viewer(DesktopTransport.Channel initial, int monitor, ScreenSink sink) {
                this.initial = initial;
                this.monitor = monitor;
                handoff = new Handoff<>(sink);
            }

            void run(boolean economy) throws Exception {
                // Start the relay screen now and race the direct probe against it.
                if (probeWindowsWan(peer, initial.route)) retryDirect();
                Screen first = null;
                while (!probe.cancelled) {
                    var source = handoff.direct;
                    try {
                        if (source == null && first == null) first = new Screen(initial, monitor, economy);
                        var screen = source == null ? first : source;
                        handoff.present(source, screen.next(), screen.layout, screen.connection.route);
                    } catch (Exception failure) {
                        // A successful handoff closes the old reader, including an idle WAN stream.
                        if (source == handoff.direct) throw failure;
                    }
                }
            }

            synchronized void retryDirect() {
                if (initial.route != ConnectionRoute.RELAY || handoff.direct != null || checking || probe.cancelled ||
                        System.nanoTime() < retryAt) return;
                checking = true;
                CompletableFuture.runAsync(() -> tryDirect(null));
            }

            synchronized void retryLan(Network network) {
                var active = handoff.direct;
                if (probe.cancelled || (active == null ? initial : active.connection).route == ConnectionRoute.LAN) return;
                if (checking) { pendingLan = network; return; }
                checking = true;
                CompletableFuture.runAsync(() -> tryDirect(network));
            }

            private void tryDirect(Network network) {
                DesktopTransport.Channel candidate = null;
                boolean promoted = false;
                try {
                    probe.check();
                    // Retry LAN and the saved WAN first. A router may assign a new port on every lease.
                    Address reported = null;
                    Peer target = network == null ? routePeer : localPeer(network);
                    if (target == null) return;
                    candidate = network == null ? openRoute(target, null, cooldown, RouteOrder.DIRECT_ONLY) : openLan(target, network);
                    if (candidate == null) {
                        probe.check();
                        try (var relay = transport.openWanProbe(peer.invitation(), peer.fingerprint())) {
                            probe.attach(relay);
                            var reply = request(relay, "connection.candidates", Wire.json("automaticWan", true), 10);
                            var routes = Wire.object(reply.data());
                            reportedRoutes = routes;
                            Address lan = reportedLan(peer, routes, localNetwork());
                            if (lan != null) target = peer.withLan(lan);
                            reported = reportedWan(peer, routes);
                            // Only a new mapping can reopen a port still on cooldown.
                            if (reported != null && routes.optJSONObject("wan") != null)
                                cooldown.remove(reported.host() + ":" + reported.port());
                        }
                        if (target.host().isEmpty() && reported == null) return;
                        probe.check();
                        candidate = openRoute(target, reported, cooldown, RouteOrder.DIRECT_ONLY);
                        if (candidate == null) return;
                    }
                    probe.attach(candidate);
                    var screen = new Screen(candidate, monitor, false);
                    var previous = handoff.direct;
                    promoted = handoff.present(screen, screen.next(), screen.layout, candidate.route);
                    if (!promoted) return;
                    if (candidate.route == ConnectionRoute.LAN) routePeer = target;
                    if (reported != null) temporaryWan = reported;
                    preferDirect(candidate.route);
                    (previous == null ? initial : previous.connection).close();
                } catch (Exception unavailable) {
                    // Keep the current stream until a pinned replacement proves usable.
                } finally {
                    if (!promoted) DesktopTransport.close(candidate);
                    synchronized (this) {
                        checking = false;
                        if (pendingLan != null) {
                            var next = pendingLan;
                            pendingLan = null;
                            retryLan(next);
                        } else if (initial.route == ConnectionRoute.RELAY && handoff.direct == null && !probe.cancelled) {
                            long delay = directRetryNanos(peer, ++failures);
                            retryAt = System.nanoTime() + delay;
                            // Match the PC's first two mapping retries, then rely on the normal heartbeat.
                            if (delay < RETRY_NANOS)
                                CompletableFuture.delayedExecutor(delay, TimeUnit.NANOSECONDS).execute(this::retryDirect);
                        }
                    }
                }
            }

            @Override public void close() {
                var active = handoff.finish();
                probe.close();
                if (active != null) active.connection.close();
                initial.close();
            }
        }

        final class Rpc implements Closeable {
            private final String opener;
            private volatile DesktopTransport.Channel channel;
            private volatile int generation;
            private volatile ConnectionRoute preferred;
            Rpc(String opener) { this.opener = opener; }

            synchronized DesktopTransport.Channel take() {
                var active = channel;
                channel = null;
                preferred = null;
                return active;
            }

            synchronized void prepareInput() {
                if (channel != null && preferred == null) return;
                try { call(opener, Wire.json(), true, null); }
                catch (Exception ignored) { close(); } // Real input can reopen or use the relay.
            }

            synchronized void pulseDirect() throws Rejected {
                var active = channel;
                if (active == null || active.route != ConnectionRoute.WAN || preferred != null) return;
                try {
                    long started = System.nanoTime();
                    request(active, "session.heartbeat", Wire.json("interactive", true), 3);
                    LatencyTrace.mark("pulseUs", -1, (System.nanoTime() - started) / 1000);
                }
                catch (Rejected refused) { close(); throw refused; }
                catch (Exception unavailable) { close(); }
            }

            Object call(String operation, JSONObject args) throws Exception { return call(operation, args, false, null); }

            boolean applyInput(JSONObject input, BooleanSupplier permitted) throws Exception {
                var result = call("ui.input", input, false, permitted);
                return result instanceof JSONObject data && Boolean.TRUE.equals(data.opt("applied"));
            }

            private synchronized Object call(String operation, JSONObject args, boolean directOnly, BooleanSupplier permitted) throws Exception {
                if (preferred != null) {
                    var route = preferred;
                    preferred = null;
                    var previous = channel;
                    if (previous != null && (previous.route == ConnectionRoute.RELAY ||
                            previous.route == ConnectionRoute.WAN && route == ConnectionRoute.LAN)) close();
                }
                int current = generation;
                try {
                    if (channel == null) {
                        var next = directOnly ? openRoute(routePeer, temporaryWan, cooldown, RouteOrder.DIRECT_ONLY) : open();
                        if (next == null) return null;
                        channel = next;
                        if (current != generation) throw new UiError.Io(R.string.support_view_paused);
                        var started = request(next, opener, opener.equals("session.heartbeat") ? Wire.json("keepAlive", true) : Wire.json(), 10);
                        if (opener.equals("session.heartbeat")) controlRoute = next.route;
                        if (opener.equals(operation)) return started.data();
                    }
                    if (directOnly) return null;
                    var active = channel;
                    if (active == null) throw new UiError.Io(R.string.support_view_paused);
                    // Opening a route can take seconds. A cancelled proposal must not survive it.
                    if (permitted != null && !permitted.getAsBoolean()) return null;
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

    static void checkShutdown(JSONObject status) throws Rejected {
        if (Boolean.TRUE.equals(status.opt("shuttingDown")) || PhoneReceiver.SHUTTING_DOWN.equals(status.opt("error")))
            throw new Rejected(PhoneReceiver.SHUTTING_DOWN, status.optString("message"));
    }

    static Geometry screenControl(JSONObject control, Geometry layout) throws IOException {
        String type = control.optString("type");
        if (PhoneReceiver.SESSION_ENDED.equals(type) || "stream_error".equals(type)) checkShutdown(control);
        return switch (type) {
            case PhoneReceiver.SESSION_ENDED -> throw new Rejected(PhoneReceiver.SESSION_ENDED, control.optString("message"));
            case "stream_error" -> {
                String detail = control.optString("message");
                if (detail.isBlank()) throw new UiError.Io(R.string.windows_screen_unavailable);
                throw new IOException(detail);
            }
            case "stream_geometry" -> Geometry.parse(control.optJSONObject("geometry"));
            default -> layout;
        };
    }

    interface ScreenSink { boolean frame(Wire.Packet packet, Geometry geometry, ConnectionRoute route) throws IOException; }

    // A previous reader can finish a frame during a Relay → WAN → LAN handoff.
    static final class Handoff<T> {
        private final ScreenSink sink;
        private volatile T direct;
        private ConnectionRoute activeRoute;
        private boolean finished;

        Handoff(ScreenSink sink) { this.sink = sink; }

        synchronized boolean present(T source, Wire.Packet packet, Geometry layout, ConnectionRoute route) throws IOException {
            if (finished || direct != null && source != direct &&
                    (source == null || activeRoute != ConnectionRoute.WAN || route != ConnectionRoute.LAN)) return false;
            if (!sink.frame(packet, layout, route)) return false;
            activeRoute = route;
            direct = source;
            return true;
        }

        synchronized T finish() { finished = true; return direct; }
    }

    static final class Task implements Closeable {
        volatile boolean cancelled;
        private volatile Closeable channel;
        void retryDirect() { if (channel instanceof Session.Viewer viewer) viewer.retryDirect(); }
        synchronized void attach(Closeable connection) throws IOException {
            if (cancelled) throw new UiError.Io(R.string.cancelled);
            channel = connection;
        }
        synchronized void detach(Closeable connection) { if (channel == connection) channel = null; }
        void check() throws IOException { if (cancelled) throw new UiError.Io(R.string.cancelled); }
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

    record Reply(String id, Object data) {}

    SupportClient(Context context, PhoneAccess.Identity identity) throws Exception {
        if (!identity.canControl()) throw new UiError.Io(R.string.controller_not_approved);
        this.context = context.getApplicationContext();
        this.identity = identity;
        permissions = new PhoneAccess(this.context);
        ownReceiver = (identity.relay() == null ? PhoneAccess.receiverIdentity() : identity.relay().device()).fingerprint();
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
            if (!binary.equals(data.optString("binary")) || !Wire.hashValue(data.optString("token")) ||
                    !Wire.hashValue(peer.fingerprint()) || ownReceiver.equalsIgnoreCase(peer.fingerprint()))
                return null;
            permissions.requireAccess(identity, true, peer.fingerprint());
            return new Session(peer, data.getString("token"));
        } finally { Arrays.fill(saved, (byte) 0); }
    }

    Session pair(Peer peer, String code, java.util.function.UnaryOperator<Peer> knownAddress) throws Exception {
        if (identity.relay() == null && (code == null || !code.matches("[0-9]{6}")))
            throw new UiError.Input(R.string.invalid_pairing_code);
        var failures = new java.util.HashMap<String, Long>();
        int phase = R.string.initial_pairing_request;
        try (var channel = openRoute(peer, null, failures, RouteOrder.DIRECT_FIRST)) {
            // Resolve the actual TLS certificate first. Private sessions require a one-use grant even on the LAN.
            String ticket = identity.relay() == null ? null : DeviceAccess.grant(identity, channel.fingerprint);
            try (var exchange = new PairExchange(ticket == null ? code : ticket, channel.fingerprint, binary)) {
                long checked = SystemClock.elapsedRealtime();
                channel.timeout(12000);
                var args = Wire.json("protocol", PairExchange.PROTOCOL, "binarySha256", binary,
                        "automaticWan", probeWindowsWan(peer, channel.route),
                        "controllerName", PhoneReceiveService.deviceName(context), "round", exchange.round1());
                if (ticket != null) args.put("ticket", ticket);
                var first = exchange(channel, "pair.v2", args, "", 30);
                phase = R.string.pairing_challenge_validation;
                exchange.accept1(Wire.object(first.data()));
                Wire.write(channel.output, exchange.round2());
                exchange.accept2(Wire.object(Wire.read(channel.input)));
                phase = R.string.pairing_code_confirmation;
                Wire.write(channel.output, exchange.round3());
                exchange.accept3(Wire.object(Wire.read(channel.input)));
                Wire.write(channel.output, Wire.json("proof", exchange.proof("controller", "")));
                phase = R.string.session_authorization;
                if (ticket != null || PhoneReceiver.PLATFORM.equals(peer.platform())) channel.timeout(60000);
                var grant = Wire.object(readReply(channel, first.id()).data());
                String token = grant.optString("token");
                if (!exchange.verifies(grant.optString("proof"), token)) throw new UiError.Io(R.string.pairing_verification_failed);
                if (SystemClock.elapsedRealtime() - checked >= DeviceAccess.INTERVAL_MS)
                    permissions.requireAccess(identity, true, channel.fingerprint);
                Peer verified = peer.paired(channel.fingerprint, grant.optString("platform"));
                // A manually entered support ID only acquires its device identity after pairing.
                if (channel.route == ConnectionRoute.RELAY && peer.fingerprint().isEmpty()) {
                    for (var saved : identity.computers())
                        if (saved.peer().fingerprint().equals(channel.fingerprint))
                            verified = PhoneComputers.withSavedWan(verified, saved.peer());
                    verified = knownAddress.apply(verified);
                }
                Session session = new Session(verified, token);
                session.cooldown.putAll(failures);
                session.controlRoute = channel.route;
                return session;
            }
        } catch (java.io.EOFException | javax.net.ssl.SSLException e) {
            throw new UiError.Io(R.string.pairing_connection_closed, e, context.getString(phase));
        }
    }

    static boolean probeWindowsWan(Peer peer, ConnectionRoute route) {
        return route == ConnectionRoute.RELAY && !PhoneReceiver.PLATFORM.equals(peer.platform());
    }

    static long directRetryNanos(Peer peer, int failures) {
        if (PhoneReceiver.PLATFORM.equals(peer.platform())) return RETRY_NANOS;
        return switch (failures) {
            case 1 -> TimeUnit.SECONDS.toNanos(2);
            case 2 -> TimeUnit.SECONDS.toNanos(5);
            default -> RETRY_NANOS;
        };
    }

    private Address reportedLan(Peer peer, JSONObject reply, Network network) {
        var links = network == null ? null : networks.getLinkProperties(network);
        if (links != null) for (var link : links.getLinkAddresses()) {
            var lan = reportedLan(peer, reply, link.getAddress(), link.getPrefixLength());
            if (lan != null) return lan;
        }
        return null;
    }

    static Address reportedLan(Peer peer, JSONObject reply, InetAddress local, int prefix) {
        var endpoints = reply.optJSONArray("candidates");
        if (!Wire.hashValue(peer.fingerprint()) || endpoints == null || local.getAddress().length != 4 ||
                prefix < 1 || prefix > 30) return null;
        int mask = -1 << (32 - prefix), subnet = ByteBuffer.wrap(local.getAddress()).getInt() & mask;
        for (int i = 0; i < endpoints.length(); i++) {
            var endpoint = endpoints.optJSONObject(i);
            if (endpoint == null || endpoint.optInt("port") < 1 || endpoint.optInt("port") > 65535) continue;
            var ip = PhoneRelay.ipv4(endpoint.optString("host"));
            if (ip == null || !ip.isSiteLocalAddress() || ip.equals(local)) continue;
            int address = ByteBuffer.wrap(ip.getAddress()).getInt();
            if ((address & mask) == subnet && address != subnet && address != (subnet | ~mask))
                return new Address(ip.getHostAddress(), endpoint.optInt("port"));
        }
        return null;
    }

    static Address reportedWan(Peer peer, JSONObject reply) {
        if (!Wire.hashValue(peer.fingerprint())) return null;
        var wan = reply.optJSONObject("wan");
        if (wan != null && PhoneRelay.publicIpv4(wan.optString("host")) &&
                wan.optInt("port") > 0 && wan.optInt("port") <= 65535)
            return new Address(wan.optString("host"), wan.optInt("port"));
        if (peer.wanHost().isEmpty() && !PhoneReceiver.PLATFORM.equals(peer.platform())) {
            // Windows appends the relay-observed public address after the local adapters.
            var endpoints = reply.optJSONArray("candidates");
            if (endpoints != null) for (int i = endpoints.length() - 1; i >= 0; i--) {
                var endpoint = endpoints.optJSONObject(i);
                if (endpoint != null && endpoint.optInt("port") == DEFAULT_PORT && PhoneRelay.publicIpv4(endpoint.optString("host")))
                    return new Address(endpoint.optString("host"), DEFAULT_PORT);
            }
        }
        return null;
    }

    private Reply exchange(DesktopTransport.Channel channel, String operation, JSONObject args, String token, int seconds) throws Exception {
        String id = UUID.randomUUID().toString();
        Wire.write(channel.output, Wire.json("id", id, "token", token, "operation", operation, "args", args,
                "timeoutSeconds", seconds, "binarySha256", binary));
        if ("ui.input".equals(operation)) LatencyTrace.mark("inputWritten", -1, 0);
        return readReply(channel, id);
    }

    static Reply readReply(DesktopTransport.Channel channel, String id) throws Exception {
        JSONObject reply = Wire.object(Wire.read(channel.input));
        if (!id.equals(reply.optString("id"))) throw new UiError.Io(R.string.unexpected_response_id);
        if (!reply.optBoolean("ok")) throw new Rejected(reply.optString("error"), reply.optString("message"));
        return new Reply(id, reply.opt("data"));
    }

    static List<Address> directAddresses(Peer peer, Address temporaryWan) {
        var candidates = new ArrayList<Address>();
        if (!peer.host().isEmpty()) candidates.add(new Address(peer.host(), peer.port()));
        if (!peer.wanHost().isEmpty()) {
            Address wan = new Address(peer.wanHost(), peer.wanPort());
            if (!candidates.contains(wan)) candidates.add(wan);
        }
        if (temporaryWan != null && !candidates.contains(temporaryWan)) candidates.add(temporaryWan);
        return candidates;
    }

    enum RouteOrder { DIRECT_FIRST, RELAY_FIRST, DIRECT_ONLY }

    static List<Address> routeAddresses(Peer peer, Address temporaryWan, boolean hasLan, RouteOrder order) {
        var candidates = directAddresses(peer, temporaryWan);
        if (peer.invitation().isEmpty()) return candidates;
        if (!hasLan) {
            var host = PhoneRelay.ipv4(peer.host());
            if (host != null && host.isSiteLocalAddress()) candidates.remove(new Address(peer.host(), peer.port()));
        }
        if (order != RouteOrder.DIRECT_ONLY)
            candidates.add(order == RouteOrder.RELAY_FIRST ? 0 : candidates.size(), new Address("", 443));
        return candidates;
    }

    private DesktopTransport.Channel openRoute(Peer peer, Address temporaryWan, java.util.Map<String, Long> cooldown, RouteOrder order) throws Exception {
        Exception failure = null;
        Network lan = localNetwork();
        boolean allowRelay = order != RouteOrder.DIRECT_ONLY;
        var candidates = identity.relay() == null ? directAddresses(peer, temporaryWan)
                : routeAddresses(peer, temporaryWan, lan != null, order);
        long start = System.nanoTime();
        for (Address candidate : candidates) {
            String key = candidate.host() + ":" + candidate.port();
            if ((!allowRelay || candidates.size() > 1) && cooldown.getOrDefault(key, 0L) > start) continue;
            try {
                boolean local = !peer.host().isEmpty() && candidate.host().equals(peer.host()) &&
                        candidate.port() == peer.port() && !candidate.host().startsWith("127.") && !"localhost".equals(candidate.host());
                var channel = transport.open(candidate.host(), candidate.port(), peer.invitation(), peer.fingerprint(), local ? lan : null);
                cooldown.remove(key);
                return channel;
            } catch (IOException e) {
                failure = e;
                if (!candidate.host().isEmpty()) cooldown.put(key, System.nanoTime() + RETRY_NANOS);
            }
        }
        if (!allowRelay) return null; // A background probe can keep using its existing relay.
        if (failure != null) throw failure;
        throw new UiError.Io(R.string.no_connection_route);
    }

    // Serialize the signed request and its snapshot so a delayed refresh cannot undo a deletion.
    private static final Object ROSTER_LOCK = new Object();

    private boolean updateRoster(PhoneAccess access, String removed) throws Exception {
        if (identity.relay() == null) throw new UiError.Io(R.string.relay_is_offline);
        synchronized (ROSTER_LOCK) {
            var request = PhoneComputers.rosterRequest(ownReceiver, removed);
            var response = transport.roster(Wire.utf8(request.toString()));
            return access.confirmRoster(identity, response, removed);
        }
    }

    boolean syncDevices(PhoneAccess access) throws Exception {
        return updateRoster(access, "");
    }

    void removeDevice(PhoneAccess access, String fingerprint) throws Exception {
        updateRoster(access, fingerprint.toUpperCase(Locale.ROOT));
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
                    String rawName = name(data.optString("name"));
                    String name = PhoneComputers.label(rawName);
                    String id = invitation(data.optString("id"));
                    if (!name.isEmpty() && !id.isEmpty() && Wire.hashValue(fingerprint))
                        peers.add(new Peer(name, "", DEFAULT_PORT, fingerprint, id, "", DEFAULT_PORT,
                                rawName.endsWith(PhoneReceiver.RELAY_NAME_SUFFIX) ? PhoneReceiver.PLATFORM : ""));
                }
            } catch (Exception e) { notice = UiError.message(context, e, R.string.relay_is_offline); }
            return new Discovery(peers, notice);
        });
        List<Peer> local;
        try { local = lanPeers(); } catch (Exception unavailable) { local = List.of(); }
        Discovery remote = relay.get();
        var merged = new LinkedHashMap<String, Peer>();
        for (Peer peer : local) merged.put(peer.fingerprint(), peer);
        for (Peer peer : remote.peers()) merged.merge(peer.fingerprint(), peer, (direct, fallback) ->
                new Peer(direct.name(), direct.host(), direct.port(), direct.fingerprint(), fallback.invitation(), "", DEFAULT_PORT, direct.platform()));
        merged.remove(ownReceiver);
        var sorted = new ArrayList<>(merged.values());
        sorted.sort(Comparator.comparing(Peer::name, String.CASE_INSENSITIVE_ORDER));
        return new Discovery(sorted, remote.notice());
    }

    // Windows can issue a different nonce for each broadcast, in either arrival order.
    static final class DiscoveryChallenges {
        private final LinkedHashMap<InetSocketAddress, HashSet<String>> signed = new LinkedHashMap<>();
        private final HashSet<InetSocketAddress> answered = new HashSet<>();
        private final int broadcasts;
        private int remaining = 32;

        DiscoveryChallenges(int broadcasts) { this.broadcasts = broadcasts; }

        boolean shouldSign(InetSocketAddress endpoint, String nonce) {
            if (remaining == 0 || answered.contains(endpoint) || !Wire.hashValue(nonce)) return false;
            var nonces = signed.computeIfAbsent(endpoint, ignored -> new HashSet<>());
            if (nonces.size() >= broadcasts || !nonces.add(nonce)) return false;
            remaining--;
            return true;
        }

        boolean accept(InetSocketAddress endpoint, String nonce) {
            var nonces = signed.get(endpoint);
            return nonces != null && nonces.contains(nonce) && answered.add(endpoint);
        }
    }

    private List<Peer> lanPeers() throws Exception {
        Network network = localNetwork();
        if (network == null) return List.of();
        String discovery = identity.relay() == null ? null : DeviceAccess.discovery(identity);
        String identityHash = Wire.hash(DISCOVERY);
        try (var socket = new DatagramSocket(null)) {
            socket.bind(new InetSocketAddress(0));
            network.bindSocket(socket);
            socket.setBroadcast(true);
            byte[] query = Wire.utf8(DISCOVERY);
            var destinations = broadcasts(network);
            for (InetAddress destination : destinations)
                try { socket.send(new DatagramPacket(query, query.length, destination, DISCOVERY_PORT)); }
                catch (IOException ignored) {}

            var peers = new LinkedHashMap<String, Peer>();
            var challenges = new DiscoveryChallenges(destinations.size());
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
                        if (!challenges.shouldSign(endpoint, nonce)) continue;
                        var proof = Wire.json("nonce", nonce, "binary", binary, "proof", identity.sign(nonce, identityHash, "support.discover", binary),
                                "mobile", identity.credential());
                        if (discovery != null) proof.put("discovery", discovery);
                        byte[] bytes = Wire.utf8(proof.toString());
                        socket.send(new DatagramPacket(bytes, bytes.length, endpoint));
                    } else {
                        String fp = info.optString("fingerprint").toUpperCase(Locale.ROOT);
                        String name = PhoneComputers.label(info.optString("name"));
                        int port = info.optInt("port");
                        if (!Wire.hashValue(fp) || name.isEmpty() || port < 1 || port > 65535 || !challenges.accept(endpoint, nonce)) continue;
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
            throw new UiError.Input(R.string.invalid_wake_parameters);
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
