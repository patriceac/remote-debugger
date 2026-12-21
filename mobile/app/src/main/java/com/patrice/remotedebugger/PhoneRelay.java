package com.patrice.remotedebugger;

import org.json.JSONObject;

import java.io.Closeable;
import java.net.InetAddress;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.Semaphore;
import java.util.concurrent.TimeUnit;

import okhttp3.Dns;
import okhttp3.OkHttpClient;
import okhttp3.Request;
import okhttp3.Response;
import okhttp3.WebSocket;
import okhttp3.WebSocketListener;

final class PhoneRelay implements Closeable {
    interface Receiver { void accept(DesktopTransport.RelayPipe bridge, Observed peer) throws Exception; }

    private final OkHttpClient http = new OkHttpClient.Builder().followRedirects(false).followSslRedirects(false)
            .connectTimeout(8, TimeUnit.SECONDS).pingInterval(20, TimeUnit.SECONDS).build();
    private final OkHttpClient agent = http.newBuilder().dns(host -> DesktopTransport.probeAddresses(Dns.SYSTEM.lookup(host))).build();
    private final PhoneAccess.Relay profile;
    private final String invitation, name, fingerprint, key = DesktopTransport.nonce();
    private final ScheduledExecutorService workers;
    private final Receiver receive;
    private final Runnable changed;
    private final Semaphore channels = new Semaphore(6);
    private WebSocket registration;
    private volatile boolean ready, stopping, closed;
    private volatile String publicAddress = "";

    PhoneRelay(PhoneAccess.Relay profile, String invitation, String name, String fingerprint,
               ScheduledExecutorService workers, Receiver receive, Runnable changed) {
        this.profile = profile; this.invitation = invitation; this.name = name; this.fingerprint = fingerprint;
        this.workers = workers; this.receive = receive; this.changed = changed;
    }

    void start() { workers.scheduleAtFixedRate(this::pulse, 0, 15, TimeUnit.SECONDS); }
    boolean ready() { return ready; }
    String publicAddress() { return publicAddress; }
    void stopAccepting() { stopping = true; }

    static boolean publicIpv4(String host) { return address(host, false) != null; }

    // Both addresses come from the relay's registration and channel-open messages, never RPC arguments.
    record Observed(String host, InetAddress controller) {
        static Observed from(String host, String source) {
            var controller = address(source, true);
            return controller == null || address(host, true) == null || host.equals(source) ? null : new Observed(host, controller);
        }
    }

    static InetAddress ipv4(String host) {
        if (host == null || !host.matches("(?:[0-9]{1,3}\\.){3}[0-9]{1,3}")) return null;
        var parts = host.split("\\.");
        byte[] bytes = new byte[4];
        for (int i = 0; i < bytes.length; i++) {
            int n = Integer.parseInt(parts[i]);
            if (n > 255 || (parts[i].length() > 1 && parts[i].startsWith("0"))) return null;
            bytes[i] = (byte)n;
        }
        try { return InetAddress.getByAddress(bytes); }
        catch (java.net.UnknownHostException invalid) { return null; }
    }

    private static InetAddress address(String host, boolean callback) {
        var ip = ipv4(host);
        if (ip == null) return null;
        byte[] bytes = ip.getAddress();
        int first = bytes[0] & 255, second = bytes[1] & 255;
        if (ip.isLoopbackAddress() || ip.isLinkLocalAddress() || ip.isSiteLocalAddress() || first == 0 || first >= 224 ||
                first == 100 && second >= 64 && second <= 127) return null;
        if (callback && (host.startsWith("192.0.0.") || host.startsWith("192.0.2.") || host.startsWith("192.88.99.") ||
                first == 198 && (second == 18 || second == 19) || host.startsWith("198.51.100.") || host.startsWith("203.0.113."))) return null;
        return ip;
    }

    private Request.Builder request(String route) throws Exception {
        return DeviceAccess.request(profile.origin(), profile.device(), "/v1/sessions/" + invitation + "/" + route, null, key);
    }

    private synchronized void pulse() {
        if (closed || stopping) return;
        if (registration != null && registration.send("ping")) return;
        if (registration != null) registration.cancel();
        Request.Builder request;
        try { request = request("agent"); }
        catch (Exception unavailable) { registration = null; ready = false; changed.run(); return; }
        registration = agent.newWebSocket(request.header("X-Automatic-WAN", "1")
                .header("X-Computer-Name", URLEncoder.encode(name, StandardCharsets.UTF_8).replace("+", "%20"))
                .header("X-Computer-Fingerprint", fingerprint).build(), new WebSocketListener() {
            @Override public void onMessage(WebSocket socket, String text) { message(socket, text); }
            @Override public void onFailure(WebSocket socket, Throwable error, Response response) { lost(socket); }
            @Override public void onClosing(WebSocket socket, int code, String reason) { lost(socket); }
        });
    }

    private synchronized void message(WebSocket socket, String text) {
        if (closed || stopping || socket != registration || "pong".equals(text)) return;
        try {
            var message = new JSONObject(text);
            if ("registered".equals(message.optString("type"))) {
                String detected = message.optString("publicIp");
                publicAddress = publicIpv4(detected) ? detected : "";
                ready = true;
                changed.run();
            } else if (ready && "open".equals(message.optString("type"))) {
                String channel = message.optString("channel");
                if (!channel.matches("[a-f0-9]{32}") || !channels.tryAcquire()) return;
                var peer = Observed.from(publicAddress, message.optString("controllerIp"));
                try {
                    workers.execute(() -> {
                        try { if (!closed && !stopping) receive.accept(new DesktopTransport.RelayPipe(http, request("channels/" + channel).build(), false), peer); }
                        catch (Exception ignored) { /* A cancelled connection owns its retry. */ }
                        finally { channels.release(); }
                    });
                } catch (RejectedExecutionException stopped) { channels.release(); }
            }
        } catch (org.json.JSONException invalid) { lost(socket); }
    }

    private synchronized void lost(WebSocket socket) {
        socket.cancel();
        if (socket != registration) return;
        registration = null;
        ready = false;
        publicAddress = "";
        if (!closed) changed.run();
    }

    @Override public synchronized void close() {
        closed = true;
        ready = false;
        publicAddress = "";
        if (registration != null) registration.cancel();
        registration = null;
        http.dispatcher().cancelAll();
        http.connectionPool().evictAll();
    }
}
