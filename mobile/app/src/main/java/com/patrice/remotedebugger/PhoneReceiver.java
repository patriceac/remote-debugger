package com.patrice.remotedebugger;

import android.net.ConnectivityManager;
import android.net.NetworkCapabilities;
import android.os.SystemClock;

import org.json.JSONArray;
import org.json.JSONObject;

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
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.Semaphore;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;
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
    private static final String SHARING_STOPPED = "The phone stopped sharing.";
    static final String DISCOVERY = "REMOTEDEBUGGER_DISCOVER_V2";
    static final int DISCOVERY_PORT = 45833;
    private static final String CAPTURE_DENIED = "screen_sharing_not_approved";
    static final long IDLE_MS = 30_000;
    static final long CLOSE_GRACE_MS = 2_000;
    static final Set<String> VIEW_OPERATIONS = Set.of("session.heartbeat", "session.disconnect", "session.end",
            "connection.candidates", "status", "monitors", "screen.stream", "screen.refresh", "screen.lock", "screenshot", "ui.input.open", "ui.input");

    record Grant(String token, String publicKey, String binary, String name) {
        boolean authorizes(String key, JSONObject received) {
            return publicKey.equals(key) && binary.equalsIgnoreCase(received.optString("binarySha256")) &&
                    MessageDigest.isEqual(Wire.utf8(token), Wire.utf8(received.optString("token")));
        }
    }
    private record Challenge(String nonce, long expires) {}
    static final class Refused extends IOException {
        final String code;
        Refused(String code, String message) { super(message); this.code = code; }
    }

    private final String name, fingerprint, invitation, pairingSecret, relayBinding;
    private final boolean allowTouch;
    private final Supplier<PhoneCapture.Frame> frames;
    private final Supplier<PhoneCapture.Geometry> geometry;
    private final BooleanSupplier authorizeCapture;
    private final Runnable changed, ended;
    private final SSLContext tls;
    private final ScheduledExecutorService workers = Executors.newScheduledThreadPool(10);
    private final Semaphore slots = new Semaphore(7);
    private final Set<Socket> sockets = ConcurrentHashMap.newKeySet();
    private final ServerSocket listener;
    private final DatagramSocket discovery;
    private final Inet4Address address;
    private final PhoneRelay relay;
    private volatile long lastContact;
    private volatile Grant grant;
    private volatile boolean closed, pairing, visible = true;

    PhoneReceiver(String name, boolean allowTouch, ConnectivityManager networks, PhoneAccess.Relay profile,
                  Supplier<PhoneCapture.Frame> frames, Supplier<PhoneCapture.Geometry> geometry,
                  BooleanSupplier authorizeCapture, Runnable changed, Runnable ended) throws Exception {
        this.name = name;
        this.allowTouch = allowTouch;
        this.frames = frames;
        this.geometry = geometry;
        this.authorizeCapture = authorizeCapture;
        this.changed = changed;
        this.ended = ended;
        invitation = DesktopTransport.nonce().substring(0, 16);
        pairingSecret = profile.secret(invitation);
        relayBinding = Wire.hash(profile.accessKey().toUpperCase(Locale.ROOT));
        var identity = PhoneAccess.receiverIdentity();
        fingerprint = identity.fingerprint();
        tls = SSLContext.getInstance("TLS");
        tls.init(new KeyManager[]{new ReceiverKey(identity)}, new TrustManager[]{new ControllerTrust()}, new SecureRandom());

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
    }

    String endpoint() { return listener == null ? "" : address.getHostAddress() + ":" + listener.getLocalPort(); }
    boolean relayReady() { return relay.ready(); }
    String controller() { var active = grant; return active == null ? "" : active.name(); }
    void setVisible(boolean visible) { this.visible = visible; }

    private synchronized void startPairing() throws Refused {
        if (!visible || closed) throw new Refused(SESSION_ENDED, "Open Remote Debugger on the phone to connect.");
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
            try (var exchange = new PairExchange("agent", pairingSecret, fingerprint, binary)) {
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
                if (!authorizeCapture.getAsBoolean())
                    throw new Refused(CAPTURE_DENIED, "Android screen sharing was not approved. Open Remote Debugger on the phone and try again.");

                String label = controllerName(args.optString("controllerName"));
                String token = DesktopTransport.nonce();
                synchronized (this) {
                    if (closed) throw new Refused(SESSION_ENDED, SHARING_STOPPED);
                    lastContact = SystemClock.elapsedRealtime();
                    grant = new Grant(token, key, binary, label);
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
            try { serve(listener.accept()); }
            catch (IOException error) { if (!closed) ended.run(); return; }
        }
    }

    private void serve(Socket raw) { serve(raw, null); }

    private void serveRelay(DesktopTransport.RelayPipe bridge) throws Exception {
        try { serve(bridge.open(), bridge); }
        catch (Exception error) { DesktopTransport.close(bridge); throw error; }
    }

    private void serve(Socket raw, Closeable bridge) {
        if (closed || (!visible && grant == null) || !slots.tryAcquire()) {
            DesktopTransport.close(raw); DesktopTransport.close(bridge); return;
        }
        sockets.add(raw);
        try {
            workers.execute(() -> {
                try (raw) { exchange(raw); }
                catch (Exception ignored) { /* Closing an unsuccessful channel leaves receiving available. */ }
                finally { sockets.remove(raw); slots.release(); }
            });
        } catch (java.util.concurrent.RejectedExecutionException stopped) {
            sockets.remove(raw); slots.release(); DesktopTransport.close(raw); DesktopTransport.close(bridge);
        }
    }

    private void exchange(Socket raw) throws Exception {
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
            var output = new DataOutputStream(socket.getOutputStream());
            boolean persistent = false;
            PhoneTouch.Input controls = null;
            String id = "";
            try {
                do {
                    var request = Wire.object(Wire.read(input));
                    id = request.optString("id");
                    String operation = request.optString("operation");
                    if (id.isEmpty() || id.length() > 64) return;
                    if ("pair.v2".equals(operation)) { pair(request, id, key, input, output); return; }
                    var active = grant;
                    if (!permitted(active, certificate) || !active.authorizes(key, request))
                        throw new Refused("access_denied", "This phone support session has ended.");
                    if (!VIEW_OPERATIONS.contains(operation)) throw new Refused("unsupported", "This operation is unavailable on Android.");
                    if (controls != null && !"ui.input".equals(operation))
                        throw new Refused("unsupported", "This channel accepts only remote input.");
                    lastContact = SystemClock.elapsedRealtime();
                    var args = request.optJSONObject("args");
                    if (args == null) args = Wire.json();
                    switch (operation) {
                        case "session.heartbeat" -> {
                            persistent |= args.optBoolean("keepAlive");
                            reply(output, id, Wire.json("machine", name, "platform", PLATFORM, "persistent", persistent,
                                    "session", Wire.json("connected", true, "hasPaired", true, "ready", true, "state", "connected"),
                                    "maintenance", Wire.json("active", false), "inputAllowed", allowTouch && PhoneTouch.ready(),
                                    "canLockScreen", allowTouch && geometry.get() != null && PhoneTouch.canLockScreen()));
                        }
                        case "screen.lock", "session.end", "session.disconnect" -> {
                            var result = sessionAction(operation, args, () -> lockScreen(active, certificate));
                            reply(output, id, result);
                            if ("session.end".equals(operation)) { close(); ended.run(); }
                            return;
                        }
                        case "connection.candidates" -> {
                            var candidates = new JSONArray();
                            var result = Wire.json("candidates", candidates);
                            if (listener != null) {
                                candidates.put(Wire.json("host", address.getHostAddress(), "port", listener.getLocalPort()));
                                String wan = relay.publicAddress();
                                if (!wan.isEmpty()) result.put("wan", Wire.json("host", wan, "port", listener.getLocalPort()));
                            }
                            reply(output, id, result);
                        }
                        case "status" -> reply(output, id, Wire.json("machine", name, "platform", PLATFORM));
                        case "monitors" -> { var display = layout(); reply(output, id, new JSONArray().put(Wire.json("index", 0, "primary", true,
                                "x", 0, "y", 0, "width", display.width(), "height", display.height()))); }
                        case "screen.refresh" -> reply(output, id, Wire.json("ready", true));
                        case "screenshot" -> reply(output, id, screenshot(frame(active, certificate), 0));
                        case "screen.stream" -> { stream(id, args, active, certificate, input, output); return; }
                        case "ui.input.open" -> {
                            controls = new PhoneTouch.Input(); persistent = true;
                            socket.setSoTimeout(35000);
                            reply(output, id, Wire.json("ready", true, "inputBatches", true));
                        }
                        case "ui.input" -> {
                            if (controls == null) throw new Refused("invalid_input", "Open the phone input channel first.");
                            boolean applied = controls.apply(args, geometry, () -> allowTouch && permitted(active, certificate));
                            reply(output, id, Wire.json("sent", applied, "applied", applied));
                        }
                        default -> throw new AssertionError(operation);
                    }
                } while (persistent && !closed);
            } catch (Refused denied) {
                try { Wire.write(output, Wire.json("id", id, "ok", false, "error", denied.code, "message", denied.getMessage())); }
                finally { if (CAPTURE_DENIED.equals(denied.code)) ended.run(); }
            }
        }
    }

    private boolean permitted(Grant active, X509Certificate certificate) {
        return !closed && active != null && active == grant && certificate.getNotAfter().getTime() > System.currentTimeMillis();
    }

    private synchronized boolean lockScreen(Grant active, X509Certificate certificate) {
        return allowTouch && permitted(active, certificate) && geometry.get() != null && PhoneTouch.lockScreen();
    }

    static JSONObject sessionAction(String operation, JSONObject args, BooleanSupplier requestLock) throws Refused {
        boolean lock = "screen.lock".equals(operation) || Boolean.TRUE.equals(args.opt("lockScreen"));
        if (lock && !requestLock.getAsBoolean())
            throw new Refused("lock_failed", "The phone could not lock its screen.");
        if ("screen.lock".equals(operation)) return Wire.json("lockRequested", true);
        String result = "session.end".equals(operation) ? "ended" : "disconnected";
        return lock ? Wire.json(result, true, "lockRequested", true) : Wire.json(result, true);
    }

    private PhoneCapture.Geometry layout() throws Refused {
        var layout = geometry.get();
        if (layout == null) throw new Refused("screen_unavailable", "Wait for the phone to share its screen.");
        return layout;
    }

    private PhoneCapture.Frame frame(Grant active, X509Certificate certificate) throws Exception {
        for (int attempt = 0; attempt < 80 && permitted(active, certificate); attempt++) {
            var frame = frames.get();
            if (frame != null) return frame;
            Thread.sleep(25);
        }
        if (closed) throw new Refused(SESSION_ENDED, SHARING_STOPPED);
        throw new Refused("screen_unavailable", "The Android screen is unavailable.");
    }

    private static JSONObject screenshot(PhoneCapture.Frame frame, long sequence) {
        return Wire.json("sequence", sequence, "capturedUtc", Instant.ofEpochMilli(frame.captured()).toString(),
                "geometry", frame.geometry().json(), "encodedWidth", frame.width(), "encodedHeight", frame.height(),
                "captureEncodeMs", 0, "mime", "image/jpeg", "data", Wire.base64(frame.jpeg()));
    }

    private void stream(String id, JSONObject args, Grant active, X509Certificate certificate,
                        DataInputStream input, DataOutputStream output) throws Exception {
        var current = frame(active, certificate);
        var display = current.geometry();
        boolean adaptive = "auto".equals(args.optString("codec"));
        if (adaptive) reply(output, id, Wire.json("type", "stream_started", "codec", "jpeg", "geometry", display.json(), "signedOut", false));
        long sequence = 0;
        int interval = 1000 / Math.max(1, Math.min(12, args.optInt("fps", 12)));
        while (permitted(active, certificate)) {
            try { current = frame(active, certificate); }
            catch (Refused failure) { if (!closed) throw failure; break; }
            if (adaptive && !display.equals(current.geometry())) {
                display = current.geometry();
                Wire.writePacket(output, 3, -1, current.captured(), Wire.utf8(Wire.json("type", "stream_geometry", "codec", "jpeg",
                        "geometry", display.json(), "signedOut", false).toString()));
                acknowledge(input, -1);
            }
            if (!permitted(active, certificate)) break;
            if (adaptive) Wire.writePacket(output, 1, sequence, current.captured(), current.jpeg());
            else reply(output, id, screenshot(current, sequence));
            acknowledge(input, sequence++);
            lastContact = SystemClock.elapsedRealtime();
            Thread.sleep(interval);
        }
        if (adaptive && closed)
            Wire.writePacket(output, 3, -1, System.currentTimeMillis(),
                    Wire.utf8(Wire.json("type", SESSION_ENDED, "message", SHARING_STOPPED).toString()));
    }

    private static void acknowledge(DataInputStream input, long sequence) throws IOException {
        if (Wire.object(Wire.read(input)).optLong("sequence", Long.MIN_VALUE) != sequence)
            throw new IOException("The controller acknowledged a different screen frame.");
    }

    private void discover() {
        var pending = new LinkedHashMap<InetSocketAddress, Challenge>();
        byte[] buffer = new byte[2049];
        try {
            String target = Wire.hash(DISCOVERY);
            while (!closed) {
                var packet = new DatagramPacket(buffer, buffer.length);
                discovery.receive(packet);
                if (packet.getLength() > 2048 || !visible || grant != null || pairing) continue;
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
                        if (PhoneAccess.verifyControllerProof(new JSONObject(text), challenge.nonce(), target, relayBinding))
                            sendDiscovery(sender, Wire.json("nonce", challenge.nonce(), "peer", Wire.json("name", name,
                                    "host", address.getHostAddress(), "port", listener.getLocalPort(), "fingerprint", fingerprint,
                                    "supportId", invitation, "platform", PLATFORM)));
                    } catch (Exception ignored) { /* Unverified discovery requests receive no identity. */ }
                }
            }
        } catch (Exception ignored) { /* The phone can still accept its displayed address. */ }
    }

    private void sendDiscovery(InetSocketAddress sender, JSONObject message) throws IOException {
        byte[] bytes = Wire.utf8(message.toString());
        discovery.send(new DatagramPacket(bytes, bytes.length, sender));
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

    private void checkLifetime() {
        long now = SystemClock.elapsedRealtime();
        if (!closed && grant != null && now - lastContact >= IDLE_MS) ended.run();
    }

    private static String controllerName(String value) {
        value = value.strip();
        return value.isEmpty() || value.length() > 64 || value.chars().anyMatch(Character::isISOControl) ? "this controller" : value;
    }

    private static void reply(DataOutputStream output, String id, Object data) throws IOException {
        Wire.write(output, Wire.json("id", id, "ok", true, "data", data));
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

    private final class ControllerTrust implements X509TrustManager {
        @Override public void checkClientTrusted(X509Certificate[] chain, String type) throws CertificateException {
            if (chain == null || chain.length == 0) throw new CertificateException("Missing controller certificate.");
            String key;
            try { key = PhoneAccess.controllerKey(chain[0], relayBinding); }
            catch (Exception error) { throw new CertificateException("Unenrolled controller.", error); }
            var active = grant;
            if (closed || (!visible && (active == null || !active.publicKey().equals(key))))
                throw new CertificateException("The phone is unavailable for new connections.");
        }
        @Override public void checkServerTrusted(X509Certificate[] chain, String type) throws CertificateException {
            throw new CertificateException("Client mode is unavailable.");
        }
        @Override public X509Certificate[] getAcceptedIssuers() { return new X509Certificate[0]; }
    }
}
