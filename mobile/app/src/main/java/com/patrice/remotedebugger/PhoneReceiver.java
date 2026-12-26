package com.patrice.remotedebugger;

import android.net.ConnectivityManager;
import android.net.NetworkCapabilities;
import android.os.SystemClock;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedOutputStream;
import java.io.Closeable;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.security.MessageDigest;
import java.security.Principal;
import java.security.PrivateKey;
import java.security.SecureRandom;
import java.security.cert.CertificateException;
import java.security.cert.X509Certificate;
import java.time.Instant;
import java.util.LinkedHashMap;
import java.util.Locale;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.Semaphore;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;
import java.util.function.Predicate;
import java.util.function.Supplier;

import javax.net.ssl.KeyManager;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.TrustManager;
import javax.net.ssl.X509KeyManager;
import javax.net.ssl.X509TrustManager;

final class PhoneReceiver implements Closeable {
    static final String PLATFORM = "android";
    static final String RELAY_NAME_SUFFIX = " (Android)";
    static final String SESSION_ENDED = "session_ended";
    static final String SHUTTING_DOWN = "device_shutting_down";
    private static final String SHUTDOWN_MESSAGE = "The phone is shutting down.";
    private static final String SHARING_STOPPED = "The phone stopped sharing.";
    static final String DISCOVERY = "REMOTEDEBUGGER_DISCOVER_V2";
    static final int DISCOVERY_PORT = 45833;
    private static final String CAPTURE_DENIED = "screen_sharing_not_approved";
    static final long IDLE_MS = 30_000;
    static final long CLOSE_GRACE_MS = 2_000;
    static final Set<String> VIEW_OPERATIONS = Set.of("session.heartbeat", "session.disconnect", "session.end",
            "connection.candidates", "connection.reverse", "status", "monitors", "screen.stream", "screen.refresh", "screen.lock", "screenshot", "ui.input.open", "ui.input");

    record Grant(String token, String publicKey, String binary, String name, String controllerFingerprint) {
        boolean authorizes(String key, JSONObject received) {
            return publicKey.equals(key) && binary.equalsIgnoreCase(received.optString("binarySha256")) &&
                    MessageDigest.isEqual(Wire.utf8(token), Wire.utf8(received.optString("token")));
        }
    }

    record Callback(Grant grant, InetSocketAddress endpoint, byte[] preface) {
        static Callback request(Grant active, PhoneRelay.Observed peer, Callback parent, JSONObject args) throws Refused {
            if (active == null || args.length() != 2 || !(args.opt("ticket") instanceof String ticket) || !ticket.matches("[0-9A-F]{64}") ||
                    !(args.opt("port") instanceof Integer port) || port < 1024 || port > 65535 ||
                    (parent == null ? peer == null : parent.grant != active || parent.endpoint.getPort() != port))
                throw new Refused("access_denied", "Direct callback unavailable.");
            var target = parent == null ? new InetSocketAddress(peer.controller(), port) : parent.endpoint;
            return new Callback(active, target, Wire.utf8("R" + ticket));
        }
    }

    private record Challenge(String nonce, long expires) {}
    interface AccessCheck { void require(String mobileKey, String controller, String discovery) throws Exception; }
    static final class Refused extends IOException {
        final String code;
        Refused(String code, String message) { super(message); this.code = code; }
    }

    private final String name, fingerprint, invitation, relayBinding;
    private final PhoneAccess.Relay profile;
    private final boolean allowTouch;
    private final AccessCheck access;
    private final Supplier<PhoneCapture> capture;
    private final Predicate<String> authorizeCapture;
    private final Runnable changed, ended;
    private final SSLContext tls;
    private final ScheduledExecutorService workers = Executors.newScheduledThreadPool(10);
    private final Semaphore slots = new Semaphore(7);
    private final java.util.concurrent.atomic.AtomicReference<Socket> callbackChannel = new java.util.concurrent.atomic.AtomicReference<>();
    private final Set<Socket> sockets = ConcurrentHashMap.newKeySet();
    private final ServerSocket listener;
    private final DatagramSocket discovery;
    private final Inet4Address address;
    private final ConnectivityManager networks;
    private final PhoneRelay relay;
    private volatile long lastContact, permittedUntil;
    private volatile Grant grant;
    private volatile boolean closed, pairing, paused;
    private volatile CompletableFuture<Void> shutdownNotice;

    PhoneReceiver(String name, boolean allowTouch, ConnectivityManager networks, PhoneAccess.Relay profile,
                  AccessCheck access, Supplier<PhoneCapture> capture,
                  Predicate<String> authorizeCapture, Runnable changed, Runnable ended) throws Exception {
        this.name = name;
        this.allowTouch = allowTouch;
        this.access = access;
        this.capture = capture;
        this.authorizeCapture = authorizeCapture;
        this.changed = changed;
        this.ended = ended;
        invitation = DesktopTransport.nonce().substring(0, 16);
        this.profile = profile;
        relayBinding = profile.groupId();
        var identity = profile.device();
        fingerprint = identity.fingerprint();
        tls = SSLContext.getInstance("TLS");
        tls.init(new KeyManager[]{new ReceiverKey(identity)}, new TrustManager[]{new ControllerTrust()}, new SecureRandom());

        this.networks = networks;
        address = localAddress(networks);
        ServerSocket tcp = null;
        DatagramSocket udp = null;
        if (address != null) {
            try {
                tcp = new ServerSocket();
                tcp.setReuseAddress(true);
                tcp.bind(new InetSocketAddress(address, SupportClient.DEFAULT_PORT), 8);
                udp = new DatagramSocket(null);
                udp.setReuseAddress(true);
                udp.bind(new InetSocketAddress(DISCOVERY_PORT));
            } catch (IOException error) {
                DesktopTransport.close(tcp); DesktopTransport.close(udp);
                tcp = null; udp = null;
            }
        }
        listener = tcp;
        discovery = udp;
        relay = new PhoneRelay(profile, invitation, name + RELAY_NAME_SUFFIX, fingerprint, workers, this::serveRelay, changed);
    }

    void start() {
        if (listener != null) new Thread(this::accept, "rd-phone-listener").start();
        if (discovery != null) new Thread(this::discover, "rd-phone-discovery").start();
        relay.start();
        workers.scheduleAtFixedRate(this::checkLifetime, 2, 2, TimeUnit.SECONDS);
        workers.scheduleAtFixedRate(this::refreshAccess, DeviceAccess.INTERVAL_MS,
                DeviceAccess.INTERVAL_MS, TimeUnit.MILLISECONDS);
    }

    String endpoint() { return listener == null ? "" : address.getHostAddress() + ":" + listener.getLocalPort(); }
    boolean relayReady() { return relay.ready(); }
    String controller() { var active = grant; return active == null ? "" : active.name(); }
    long screenTimeLeft() {
        return closed || grant == null || paused ? 0 : remainingMillis(lastContact, permittedUntil, SystemClock.elapsedRealtime());
    }

    private synchronized void startPairing() throws Refused {
        if (closed) throw new Refused(SESSION_ENDED, SHARING_STOPPED);
        if (grant != null || pairing) throw new Refused("session_busy", "This phone already has a support request.");
        pairing = true;
    }

    private void pair(JSONObject request, String id, String key, DataInputStream input, DataOutputStream output) throws Exception {
        startPairing();
        try {
            var args = request.optJSONObject("args");
            if (args == null || !PairExchange.PROTOCOL.equals(args.optString("protocol")))
                throw new Refused("pairing_failed", "Update Remote Debugger on the controller.");
            String binary = args.optString("binarySha256").toUpperCase(Locale.ROOT);
            if (!Wire.hashValue(binary) || !binary.equalsIgnoreCase(request.optString("binarySha256")))
                throw new Refused("pairing_failed", "The controller identity could not be verified.");
            String ticket = args.optString("ticket"), controller;
            try { controller = DeviceAccess.accept(profile, ticket, PhoneAccess.mobileKeyHash(key)); }
            catch (Exception denied) { throw new Refused("access_denied", "Phone access could not be verified."); }
            try (var exchange = new PairExchange("agent", ticket, fingerprint, binary)) {
                var first = exchange.round1();
                exchange.accept1(Wire.object(args.opt("round")));
                reply(output, id, first);
                var second = exchange.round2();
                exchange.accept2(Wire.object(Wire.read(input)));
                Wire.write(output, second);
                var third = exchange.round3();
                exchange.accept3(Wire.object(Wire.read(input)));
                Wire.write(output, third);
                var proof = Wire.object(Wire.read(input));
                if (!exchange.verifies(proof.optString("proof"), "controller", ""))
                    throw new Refused("pairing_failed", "The controller is enrolled in a different private network.");
                requireAccess(key, controller, false);
                String label = controllerName(args.optString("controllerName"));
                LatencyTrace.mark("requestCapture", -1, 0);
                if (!authorizeCapture.test(label))
                    throw new Refused(CAPTURE_DENIED, "Android screen sharing was not approved. Open Remote Debugger on the phone and try again.");
                // The user can spend up to 45 seconds in Android's sharing dialog.
                requireAccess(key, controller, true);
                LatencyTrace.mark("captureApproved", -1, 0);

                String token = DesktopTransport.nonce();
                synchronized (this) {
                    if (closed) throw new Refused(SESSION_ENDED, SHARING_STOPPED);
                    lastContact = SystemClock.elapsedRealtime();
                    grant = new Grant(token, key, binary, label, controller);
                }
                try { reply(output, id, Wire.json("token", token, "proof", exchange.proof("agent", token), "platform", PLATFORM,
                        "touch", allowTouch && PhoneTouch.ready())); }
                catch (Exception error) { grant = null; ended.run(); throw error; }
            }
        } finally {
            pairing = false;
            changed.run();
        }
    }

    private void accept() {
        while (!closed) {
            try { serve(listener.accept(), null, null, null); }
            catch (IOException error) { if (!closed) ended.run(); return; }
        }
    }

    private void serveRelay(DesktopTransport.RelayPipe bridge, PhoneRelay.Observed peer) throws Exception {
        try { serve(bridge.open(), bridge, peer, null); }
        catch (Exception error) { DesktopTransport.close(bridge); throw error; }
    }

    private boolean serve(Socket raw, Closeable bridge, PhoneRelay.Observed peer, Callback callback) {
        if (closed || !slots.tryAcquire()) {
            DesktopTransport.close(raw); DesktopTransport.close(bridge); return false;
        }
        sockets.add(raw);
        try {
            workers.execute(() -> {
                try (raw) {
                    if (callback != null) {
                        if (closed || callback.grant != grant) return;
                        raw.connect(callback.endpoint, 3500);
                        if (closed || callback.grant != grant) return;
                        raw.getOutputStream().write(callback.preface);
                    }
                    exchange(raw, bridge != null, peer, callback);
                }
                catch (Exception ignored) { /* Closing an unsuccessful channel leaves receiving available. */ }
                finally { sockets.remove(raw); slots.release(); }
            });
            return true;
        } catch (java.util.concurrent.RejectedExecutionException stopped) {
            sockets.remove(raw); slots.release(); DesktopTransport.close(raw); DesktopTransport.close(bridge);
            return false;
        }
    }

    private void exchange(Socket raw, boolean relayChannel, PhoneRelay.Observed peer, Callback callback) throws Exception {
        raw.setTcpNoDelay(true);
        raw.setSoTimeout(10000);
        try (var socket = (SSLSocket) tls.getSocketFactory().createSocket(raw, "RemoteDebugger", raw.getPort(), true)) {
            socket.setUseClientMode(false);
            socket.setEnabledProtocols(new String[]{"TLSv1.3", "TLSv1.2"});
            socket.setNeedClientAuth(true);
            socket.startHandshake();
            socket.setSoTimeout(18000);
            var certificate = (X509Certificate) socket.getSession().getPeerCertificates()[0];
            String key = PhoneAccess.controllerKey(certificate, relayBinding);
            var input = new DataInputStream(socket.getInputStream());
            // Wire flushes every message. Group the frame header and small payloads into one TLS write.
            var output = new DataOutputStream(new BufferedOutputStream(socket.getOutputStream(), 16 * 1024));
            boolean persistent = false, callbackControl = false;
            PhoneTouch.Input controls = null;
            Grant heartbeatGrant = null;
            String id = "";
            try {
                do {
                    var request = Wire.object(Wire.read(input));
                    id = request.optString("id");
                    String operation = request.optString("operation");
                    if (id.isEmpty() || id.length() > 64) return;
                    if (callback == null && "pair.v2".equals(operation)) { pair(request, id, key, input, output); return; }
                    // Closing revokes the grant immediately. A bound heartbeat can still receive the final reason.
                    if (shutdownNotice != null && "session.heartbeat".equals(operation) &&
                            heartbeatGrant != null && heartbeatGrant.authorizes(key, request))
                        throw new Refused(SHUTTING_DOWN, SHUTDOWN_MESSAGE);
                    var active = callback == null ? grant : callback.grant;
                    if (!permitted(active, certificate) || !active.authorizes(key, request))
                        throw new Refused("access_denied", "This phone support session has ended.");
                    if (!VIEW_OPERATIONS.contains(operation)) throw new Refused("unsupported", "This operation is unavailable on Android.");
                    if (controls != null && !"ui.input".equals(operation))
                        throw new Refused("unsupported", "This channel accepts only remote input.");
                    if (callbackControl && !"connection.reverse".equals(operation))
                        throw new Refused("unsupported", "This channel accepts only direct callbacks.");
                    if (!"connection.reverse".equals(operation)) lastContact = SystemClock.elapsedRealtime();
                    if (paused && ("session.heartbeat".equals(operation) || "screen.stream".equals(operation))) {
                        paused = false;
                        changed.run();
                    }
                    var args = request.optJSONObject("args");
                    if (args == null) args = Wire.json();
                    switch (operation) {
                        case "session.heartbeat" -> {
                            heartbeatGrant = active;
                            if (shutdownNotice != null) throw new Refused(SHUTTING_DOWN, SHUTDOWN_MESSAGE);
                            persistent |= args.optBoolean("keepAlive");
                            reply(output, id, Wire.json("machine", name, "platform", PLATFORM, "persistent", persistent,
                                    "session", Wire.json("connected", true, "hasPaired", true, "ready", true, "state", "connected"),
                                    "maintenance", Wire.json("active", false), "inputAllowed", allowTouch && PhoneTouch.ready(),
                                    "canLockScreen", allowTouch && geometry() != null && PhoneTouch.canLockScreen()));
                        }
                        case "screen.lock", "session.end", "session.disconnect" -> {
                            var result = sessionAction(operation, args, () -> lockScreen(active, certificate));
                            if ("session.disconnect".equals(operation)) { paused = true; changed.run(); }
                            try { reply(output, id, result); }
                            finally { if ("session.end".equals(operation)) { close(); ended.run(); } }
                            return;
                        }
                        case "connection.candidates" -> {
                            var candidates = new JSONArray();
                            var result = Wire.json("candidates", candidates);
                            if (peer != null && Boolean.TRUE.equals(args.opt("automaticWan")))
                                result.put("reverse", Wire.json("host", peer.host(), "controller", peer.controller().getHostAddress()));
                            // A receiver created on Wi-Fi can outlive that network. Its socket
                            // cannot accept connections on the new mobile interface.
                            boolean reachable = listener != null && listenerCurrent(address, localAddress(networks));
                            LatencyTrace.mark("candidates", reachable ? 1 : 0, listener == null ? 0 : 1);
                            if (reachable) {
                                candidates.put(Wire.json("host", address.getHostAddress(), "port", listener.getLocalPort()));
                                String wan = relay.publicAddress();
                                if (!wan.isEmpty()) result.put("wan", Wire.json("host", wan, "port", listener.getLocalPort()));
                            }
                            reply(output, id, result);
                        }
                        case "connection.reverse" -> {
                            var next = Callback.request(active, peer, callback, args);
                            LatencyTrace.mark("callback", callback == null ? 0 : 1, 0);
                            if (!serve(new Socket(), null, null, next))
                                throw new Refused("session_busy", "No direct channel available.");
                            if (callback != null && !callbackControl) {
                                // A replaced router mapping can silently strand the previous control socket.
                                DesktopTransport.close(callbackChannel.getAndSet(raw));
                                persistent = callbackControl = true;
                                socket.setSoTimeout(0); // Closed with the grant. Heartbeats use a separate channel.
                            }
                            reply(output, id, Wire.json("ready", true));
                        }
                        case "status" -> reply(output, id, Wire.json("machine", name, "platform", PLATFORM));
                        case "monitors" -> { var display = layout(); reply(output, id, new JSONArray().put(Wire.json("index", 0, "primary", true,
                                "x", 0, "y", 0, "width", display.width(), "height", display.height()))); }
                        case "screen.refresh" -> { source().refresh(); reply(output, id, Wire.json("ready", true)); }
                        case "screenshot" -> {
                            var image = snapshot();
                            if (permitted(active, certificate)) reply(output, id, screenshot(image, 0));
                        }
                        case "screen.stream" -> {
                            socket.setSoTimeout(0); // A static screen may be silent. PhoneStream limits outstanding ACK time.
                            stream(id, args, active, certificate, input, output,
                                    relayChannel ? ConnectionRoute.RELAY : ConnectionRoute.direct(raw.getInetAddress()));
                            return;
                        }
                        case "ui.input.open" -> {
                            controls = new PhoneTouch.Input(); persistent = true;
                            socket.setSoTimeout(35000);
                            reply(output, id, Wire.json("ready", true, "inputBatches", true));
                        }
                        case "ui.input" -> {
                            if (controls == null) throw new Refused("invalid_input", "Open the phone input channel first.");
                            boolean interactive = switch (args.optString("kind")) {
                                case "keepAlive", "release", "pointer", "pointerLeave" -> false;
                                default -> true;
                            };
                            if (interactive) LatencyTrace.mark("arrival", -1, 0);
                            boolean applied = "keepAlive".equals(args.optString("kind"))
                                    ? allowTouch && permitted(active, certificate)
                                    : controls.apply(args, this::geometry, () -> allowTouch && permitted(active, certificate));
                            if (applied && interactive) {
                                LatencyTrace.mark("applied", -1, 0);
                                var current = capture.get();
                                if (current != null) current.interaction();
                            }
                            reply(output, id, Wire.json("sent", applied, "applied", applied));
                        }
                        default -> throw new AssertionError(operation);
                    }
                } while (persistent && !closed);
            } catch (Refused denied) {
                try { Wire.write(output, Wire.json("id", id, "ok", false, "error", denied.code, "message", denied.getMessage())); }
                finally { if (CAPTURE_DENIED.equals(denied.code)) ended.run(); }
                if (SHUTTING_DOWN.equals(denied.code)) shutdownNotice.complete(null);
            } finally {
                if (callbackControl) callbackChannel.compareAndSet(raw, null);
                if (controls != null) controls.close();
            }
        }
    }

    private boolean permitted(Grant active, X509Certificate certificate) {
        return !closed && active != null && active == grant && SystemClock.elapsedRealtime() < permittedUntil
                && certificate.getNotAfter().getTime() > System.currentTimeMillis();
    }

    private synchronized boolean lockScreen(Grant active, X509Certificate certificate) {
        return allowTouch && permitted(active, certificate) && geometry() != null && PhoneTouch.lockScreen();
    }

    static JSONObject sessionAction(String operation, JSONObject args, BooleanSupplier requestLock) throws Refused {
        boolean lock = "screen.lock".equals(operation) || Boolean.TRUE.equals(args.opt("lockScreen"));
        if (lock && !requestLock.getAsBoolean())
            throw new Refused("lock_failed", "The phone could not lock its screen.");
        if ("screen.lock".equals(operation)) return Wire.json("lockRequested", true);
        String result = "session.end".equals(operation) ? "ended" : "disconnected";
        return lock ? Wire.json(result, true, "lockRequested", true) : Wire.json(result, true);
    }

    private PhoneCapture.Geometry geometry() {
        var source = capture.get();
        return source == null ? null : source.geometry();
    }

    private PhoneCapture.Geometry layout() throws Refused {
        var layout = geometry();
        if (layout == null) throw new Refused("screen_unavailable", "Wait for the phone to share its screen.");
        return layout;
    }

    private PhoneCapture source() throws Refused {
        var source = capture.get();
        if (closed || source == null) throw new Refused(SESSION_ENDED, SHARING_STOPPED);
        return source;
    }

    private PhoneStream.Frame snapshot() throws Exception {
        var source = source();
        var viewer = new PhoneStream(PhoneStream.Profile.requested(Wire.json(), ConnectionRoute.LAN));
        source.add(viewer);
        try {
            var frame = viewer.next(3000);
            if (frame == null || frame.avc()) throw new Refused("screen_unavailable", "The Android screen is unavailable.");
            return frame;
        } finally { source.remove(viewer); }
    }

    private static JSONObject screenshot(PhoneStream.Frame frame, long sequence) {
        return Wire.json("sequence", sequence, "capturedUtc", Instant.ofEpochMilli(frame.captured()).toString(),
                "geometry", frame.geometry().json(), "encodedWidth", frame.width(), "encodedHeight", frame.height(),
                "captureEncodeMs", 0, "mime", "image/jpeg", "data", Wire.base64(frame.data()));
    }

    private void stream(String id, JSONObject args, Grant active, X509Certificate certificate,
                        DataInputStream input, DataOutputStream output, ConnectionRoute route) throws Exception {
        var source = source();
        var viewer = new PhoneStream(PhoneStream.Profile.requested(args, route));
        boolean adaptive = "auto".equals(args.optString("codec"));
        source.add(viewer);
        try {
            var frame = viewer.next(5000);
            if (shutdownNotice != null) throw new Refused(SHUTTING_DOWN, SHUTDOWN_MESSAGE);
            if (frame == null) throw new Refused("screen_unavailable", "The Android screen is unavailable.");
            var display = frame.geometry();
            String codec = frame.codec();
            if (!permitted(active, certificate)) return;
            if (adaptive) reply(output, id, Wire.json("type", "stream_started", "codec", codec, "geometry", display.json(), "signedOut", false));
            new Thread(() -> viewer.readAcks(input), "rd-phone-acks").start();
            long sequence = 0;
            while (permitted(active, certificate)) {
                if (frame == null) {
                    source.refresh();
                } else {
                    if (adaptive && (!display.equals(frame.geometry()) || !codec.equals(frame.codec()))) {
                        display = frame.geometry();
                        codec = frame.codec();
                        viewer.sending(-1, 0);
                        Wire.writePacket(output, 3, -1, frame.captured(), 0, Wire.utf8(Wire.json("type", "stream_geometry",
                                "codec", codec, "geometry", display.json(), "signedOut", false).toString()));
                    }
                    viewer.sending(sequence, frame.data().length);
                    if (frame.avc()) LatencyTrace.mark(frame.key() ? "videoKey" : "videoDelta", sequence, frame.data().length);
                    LatencyTrace.mark("send", sequence, frame.captured());
                    if (adaptive) Wire.writePacket(output, frame.avc() ? 2 : 1, sequence, frame.captured(), frame.encodeUs(), frame.data());
                    else reply(output, id, screenshot(frame, sequence));
                    sequence++;
                    lastContact = SystemClock.elapsedRealtime();
                }
                frame = viewer.next(4000);
            }
        } finally { source.remove(viewer); }
        if (adaptive && closed) {
            var notice = shutdownNotice;
            Wire.writePacket(output, 3, -1, System.currentTimeMillis(), 0, Wire.utf8(endControl(notice != null).toString()));
            if (notice != null) notice.complete(null);
        }
    }

    static JSONObject endControl(boolean shutdown) {
        return shutdown
                ? Wire.json("type", SESSION_ENDED, "error", SHUTTING_DOWN, "shuttingDown", true, "message", SHUTDOWN_MESSAGE)
                : Wire.json("type", SESSION_ENDED, "message", SHARING_STOPPED);
    }

    private void discover() {
        var pending = new LinkedHashMap<InetSocketAddress, Challenge>();
        byte[] buffer = new byte[2049];
        try {
            String target = Wire.hash(DISCOVERY);
            while (!closed) {
                var packet = new DatagramPacket(buffer, buffer.length);
                discovery.receive(packet);
                if (packet.getLength() > 2048 || closed || grant != null || pairing) continue;
                var sender = (InetSocketAddress) packet.getSocketAddress();
                if (!sameSubnet(sender.getAddress(), address)) continue;
                long now = SystemClock.elapsedRealtime();
                pending.values().removeIf(item -> item.expires() < now);
                String text = new String(buffer, 0, packet.getLength(), java.nio.charset.StandardCharsets.UTF_8);
                if (DISCOVERY.equals(text)) {
                    if (pending.size() >= 48 || pending.containsKey(sender)) continue;
                    var challenge = new Challenge(DesktopTransport.nonce(), now + 2500);
                    pending.put(sender, challenge);
                    sendDiscovery(sender, Wire.json("nonce", challenge.nonce()));
                } else {
                    var challenge = pending.remove(sender);
                    if (challenge == null) continue;
                    try {
                        var claim = new JSONObject(text);
                        String ticket = claim.optString("discovery");
                        if (!ticket.matches("[A-F0-9]{64}")) continue;
                        String key = PhoneAccess.discoveryKey(claim, challenge.nonce(), target, relayBinding);
                        if (key == null) continue;
                        access.require(PhoneAccess.mobileKeyHash(key), null, ticket);
                        if (closed || grant != null || pairing || SystemClock.elapsedRealtime() >= challenge.expires()) continue;
                        sendDiscovery(sender, Wire.json("nonce", challenge.nonce(), "peer", Wire.json("name", name,
                                "host", address.getHostAddress(), "port", listener.getLocalPort(), "fingerprint", fingerprint,
                                "supportId", invitation, "platform", PLATFORM)));
                    } catch (DeviceAccess.Denied denied) {
                        if (denied.own) { ended.run(); return; }
                    } catch (Exception ignored) { /* Unverified discovery requests receive no identity. */ }
                }
            }
        } catch (Exception ignored) { /* The phone can still accept its displayed address. */ }
    }

    private void sendDiscovery(InetSocketAddress sender, JSONObject message) throws IOException {
        byte[] bytes = Wire.utf8(message.toString());
        discovery.send(new DatagramPacket(bytes, bytes.length, sender));
    }

    static boolean listenerCurrent(Inet4Address bound, Inet4Address current) {
        return bound != null && bound.equals(current);
    }

    private static Inet4Address localAddress(ConnectivityManager manager) {
        for (var network : manager.getAllNetworks()) {
            var caps = manager.getNetworkCapabilities(network);
            var links = manager.getLinkProperties(network);
            if (links == null || caps == null || !(caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                    caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET))) continue;
            for (var link : links.getLinkAddresses()) if (link.getAddress() instanceof Inet4Address ip && !ip.isLoopbackAddress()) return ip;
        }
        return null;
    }

    private static boolean sameSubnet(InetAddress peer, Inet4Address local) {
        try {
            var nic = java.net.NetworkInterface.getByInetAddress(local);
            if (!(peer instanceof Inet4Address) || nic == null) return false;
            byte[] expected = local.getAddress(), remote = peer.getAddress();
            for (var candidate : nic.getInterfaceAddresses()) {
                if (!candidate.getAddress().equals(local)) continue;
                int bits = candidate.getNetworkPrefixLength();
                for (int i = 0; i < expected.length && bits > 0; i++, bits -= 8) {
                    int mask = 255 << Math.max(0, 8 - bits);
                    if (((expected[i] ^ remote[i]) & mask & 255) != 0) return false;
                }
                return true;
            }
        } catch (IOException ignored) {}
        return false;
    }

    private void requireAccess(String key, String controller, boolean capturing) throws Refused {
        try {
            access.require(PhoneAccess.mobileKeyHash(key), controller, null);
            permittedUntil = SystemClock.elapsedRealtime() + DeviceAccess.GRACE_MS;
        } catch (Exception problem) {
            if (capturing || problem instanceof DeviceAccess.Denied denied && denied.own) ended.run();
            throw new Refused("access_denied", "Phone access could not be verified.");
        }
    }

    private void refreshAccess() {
        var active = grant;
        if (closed || active == null) return;
        try {
            access.require(PhoneAccess.mobileKeyHash(active.publicKey()), active.controllerFingerprint(), null);
            permittedUntil = SystemClock.elapsedRealtime() + DeviceAccess.GRACE_MS;
        } catch (DeviceAccess.Denied denied) {
            permittedUntil = 0;
            close();
            ended.run();
        } catch (Exception offline) { /* The last approval expires even if the relay is unreachable. */ }
    }

    static long remainingMillis(long lastContact, long permittedUntil, long now) {
        return Math.max(0, Math.min(lastContact + IDLE_MS, permittedUntil) - now);
    }

    private void checkLifetime() {
        if (!closed && grant != null && remainingMillis(lastContact, permittedUntil, SystemClock.elapsedRealtime()) == 0) {
            close();
            ended.run();
        }
    }

    private static String controllerName(String value) {
        value = value.strip();
        return value.isEmpty() || value.length() > 64 || value.chars().anyMatch(Character::isISOControl) ? "this controller" : value;
    }

    private static void reply(DataOutputStream output, String id, Object data) throws IOException {
        Wire.write(output, Wire.json("id", id, "ok", true, "data", data));
    }

    synchronized CompletableFuture<Void> shuttingDown() {
        if (closed || grant == null) return CompletableFuture.completedFuture(null);
        shutdownNotice = new CompletableFuture<>();
        close();
        return shutdownNotice;
    }

    @Override public synchronized void close() {
        if (closed) return;
        boolean wasSharing = grant != null;
        closed = true;
        grant = null;
        relay.stopAccepting();
        DesktopTransport.close(listener);
        DesktopTransport.close(discovery);
        // Give the existing authenticated streams time to deliver their final packet over the relay.
        if (wasSharing) workers.schedule(this::closeChannels, CLOSE_GRACE_MS, TimeUnit.MILLISECONDS);
        else closeChannels();
    }

    private void closeChannels() {
        relay.close();
        for (var socket : sockets) DesktopTransport.close(socket);
        workers.shutdownNow();
    }

    private record ReceiverKey(PhoneAccess.ReceiverIdentity identity) implements X509KeyManager {
        @Override public String[] getClientAliases(String type, Principal[] issuers) { return null; }
        @Override public String chooseClientAlias(String[] types, Principal[] issuers, Socket socket) { return null; }
        @Override public String[] getServerAliases(String type, Principal[] issuers) { return type.startsWith("EC") ? new String[]{"receiver"} : null; }
        @Override public String chooseServerAlias(String type, Principal[] issuers, Socket socket) { return type.startsWith("EC") ? "receiver" : null; }
        @Override public X509Certificate[] getCertificateChain(String alias) { return new X509Certificate[]{identity.certificate()}; }
        @Override public PrivateKey getPrivateKey(String alias) { return identity.key(); }
    }

    static boolean acceptsController(boolean closed, Grant active, String verifiedKey) {
        return !closed && (active == null || active.publicKey().equals(verifiedKey));
    }

    private final class ControllerTrust implements X509TrustManager {
        @Override public void checkClientTrusted(X509Certificate[] chain, String type) throws CertificateException {
            if (chain == null || chain.length == 0) throw new CertificateException("Missing controller certificate.");
            String key;
            try { key = PhoneAccess.controllerKey(chain[0], relayBinding); }
            catch (Exception error) { throw new CertificateException("Unenrolled controller.", error); }
            if (!acceptsController(closed, grant, key))
                throw new CertificateException("The phone is unavailable for new connections.");
        }
        @Override public void checkServerTrusted(X509Certificate[] chain, String type) throws CertificateException {
            throw new CertificateException("Client mode is unavailable.");
        }
        @Override public X509Certificate[] getAcceptedIssuers() { return new X509Certificate[0]; }
    }
}
