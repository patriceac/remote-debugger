package com.patrice.remotedebugger;

import android.net.Network;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedOutputStream;
import java.io.Closeable;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.security.Principal;
import java.security.PrivateKey;
import java.security.SecureRandom;
import java.security.cert.CertificateException;
import java.security.cert.X509Certificate;
import java.time.Instant;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

import javax.net.ssl.KeyManager;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.TrustManager;
import javax.net.ssl.X509KeyManager;
import javax.net.ssl.X509TrustManager;

import okhttp3.Dns;
import okhttp3.MediaType;
import okhttp3.OkHttpClient;
import okhttp3.Request;
import okhttp3.RequestBody;
import okhttp3.Response;
import okhttp3.WebSocket;
import okhttp3.WebSocketListener;
import okio.ByteString;

final class DesktopTransport {
    private static final String DESKTOP_HOST = "RemoteDebugger";
    static final int TIMEOUT_MS = 8000;
    private static final int RECORD = 65536;
    private static final SecureRandom RANDOM = new SecureRandom();
    private final PhoneAccess.Identity identity;
    private final OkHttpClient http = new OkHttpClient.Builder().followRedirects(false).followSslRedirects(false)
            .connectTimeout(TIMEOUT_MS, TimeUnit.MILLISECONDS).readTimeout(TIMEOUT_MS, TimeUnit.MILLISECONDS)
            .pingInterval(20, TimeUnit.SECONDS).build();
    private final OkHttpClient wanProbe = http.newBuilder().dns(host -> probeAddresses(Dns.SYSTEM.lookup(host))).build();

    // The Windows firewall needs the controller IPv4 observed on this specific relay channel.
    static List<InetAddress> probeAddresses(List<InetAddress> resolved) {
        var addresses = new ArrayList<>(resolved);
        addresses.sort(Comparator.comparing(address -> !(address instanceof Inet4Address)));
        return addresses;
    }

    DesktopTransport(PhoneAccess.Identity identity) { this.identity = identity; }

    static final class Channel implements Closeable {
        final DataInputStream input;
        final DataOutputStream output;
        final String fingerprint;
        final ConnectionRoute route;
        private final SSLSocket socket;
        private final RelayPipe pipe;

        Channel(SSLSocket socket, String fingerprint, RelayPipe pipe) throws IOException {
            this.socket = socket;
            this.fingerprint = fingerprint;
            this.pipe = pipe;
            route = pipe == null ? ConnectionRoute.direct(socket.getInetAddress()) : ConnectionRoute.RELAY;
            input = new DataInputStream(socket.getInputStream());
            // Wire flushes every request. Keep its length and body in one TLS write.
            output = new DataOutputStream(new BufferedOutputStream(socket.getOutputStream(), 16 * 1024));
        }

        void timeout(int millis) throws IOException { socket.setSoTimeout(millis); }

        @Override public void close() {
            DesktopTransport.close(pipe);
            DesktopTransport.close(socket);
        }
    }

    Channel open(String host, int port, String invitation, String expectedFingerprint, Network localNetwork) throws Exception {
        return open(host, port, invitation, expectedFingerprint, localNetwork, http);
    }

    Channel openWanProbe(String invitation, String expectedFingerprint) throws Exception {
        return open("", 443, invitation, expectedFingerprint, null, wanProbe);
    }

    private Channel open(String host, int port, String invitation, String expectedFingerprint, Network localNetwork,
                         WebSocket.Factory relayClient) throws Exception {
        RelayPipe relay = null;
        Socket raw = null;
        try {
            if (host.isEmpty()) {
                if (identity.relay() == null || invitation.isEmpty()) throw new UiError.Io(R.string.relay_access_unavailable);
                relay = new RelayPipe(relayClient, relayRequest("/v1/sessions/" + invitation + "/connect"), true);
                raw = relay.open();
            } else {
                raw = localNetwork == null ? new Socket() : localNetwork.getSocketFactory().createSocket();
                raw.connect(new InetSocketAddress(host, port), 3500);
            }
            raw.setTcpNoDelay(true);
            raw.setSoTimeout(TIMEOUT_MS);
            var verifier = new AgentTrust(expectedFingerprint);
            SSLContext context = SSLContext.getInstance("TLS");
            context.init(new KeyManager[]{new PhoneKey()}, new TrustManager[]{verifier}, RANDOM);
            var tls = (SSLSocket) context.getSocketFactory().createSocket(raw, DESKTOP_HOST, port, true);
            tls.setEnabledProtocols(new String[]{"TLSv1.3", "TLSv1.2"});
            try { tls.startHandshake(); }
            catch (javax.net.ssl.SSLException e) { throw new UiError.Io(R.string.tls_handshake_failed, e, e.getMessage()); }
            if (verifier.fingerprint == null) throw new UiError.Io(R.string.remote_identity_unverified);
            return new Channel(tls, verifier.fingerprint, relay);
        } catch (Exception e) {
            close(relay);
            close(raw);
            throw e;
        }
    }

    JSONArray relayPeers() throws Exception {
        if (identity.relay() == null) return new JSONArray();
        try (Response response = http.newCall(relayRequest("/v1/clients")).execute()) {
            if (!response.isSuccessful() || response.body() == null)
                throw new UiError.Io(R.string.relay_http_error, response.code());
            byte[] body = response.body().byteStream().readNBytes(16385);
            if (body.length > 16384) throw new UiError.Io(R.string.invalid_relay_device_list);
            var result = new JSONArray(new String(body, java.nio.charset.StandardCharsets.UTF_8));
            if (result.length() > 32) throw new UiError.Io(R.string.invalid_relay_device_list);
            return result;
        }
    }

    JSONObject roster(byte[] payload) throws Exception {
        String path = "/v1/roster?sha256=" + Wire.hex(Wire.sha256(payload));
        var call = http.newCall(controllerRequest(identity, path)
                .post(RequestBody.create(payload, MediaType.get("application/json"))).build());
        call.timeout().timeout(3, TimeUnit.SECONDS);
        try (var response = call.execute()) {
            if (!response.isSuccessful() || response.body() == null)
                throw new UiError.Io(R.string.relay_http_error, response.code());
            byte[] body = response.body().byteStream().readNBytes(128 * 1024 + 1);
            if (body.length > 128 * 1024) throw new UiError.Io(R.string.invalid_relay_device_list);
            return new JSONObject(new String(body, java.nio.charset.StandardCharsets.UTF_8));
        }
    }

    private Request relayRequest(String path) throws Exception {
        return controllerRequest(identity, path).build();
    }

    static Request.Builder controllerRequest(PhoneAccess.Identity identity, String path) throws Exception {
        var relay = identity.relay();
        String now = Long.toString(Instant.now().getEpochSecond()), nonce = nonce();
        String fingerprint = Wire.hash(relay.accessKey().toUpperCase(Locale.ROOT));
        return new Request.Builder().url(relay.origin().resolve(path).toString())
                .header("Authorization", "Bearer " + relay.accessKey())
                .header("X-Controller-Time", now).header("X-Controller-Nonce", nonce)
                .header("X-Controller-Proof", identity.sign(nonce, fingerprint, "support.relay", Wire.hash(now + "\n" + path)))
                .header("X-Controller-Delegation", Wire.base64(Wire.utf8(identity.credential().toString())));
    }

    static String nonce() {
        byte[] random = new byte[32];
        RANDOM.nextBytes(random);
        return Wire.hex(random);
    }

    private final class PhoneKey implements X509KeyManager {
        @Override public String[] getClientAliases(String type, Principal[] issuers) { return type.startsWith("EC") ? new String[]{"phone"} : null; }
        @Override public String chooseClientAlias(String[] types, Principal[] issuers, Socket socket) {
            return Arrays.stream(types).anyMatch(t -> t.startsWith("EC")) ? "phone" : null;
        }
        @Override public String[] getServerAliases(String type, Principal[] issuers) { return null; }
        @Override public String chooseServerAlias(String type, Principal[] issuers, Socket socket) { return null; }
        @Override public X509Certificate[] getCertificateChain(String alias) { return new X509Certificate[]{identity.certificate()}; }
        @Override public PrivateKey getPrivateKey(String alias) { return identity.signingKey(); }
    }

    private static final class AgentTrust implements X509TrustManager {
        private final String expected;
        private String fingerprint;
        AgentTrust(String expected) { this.expected = expected; }
        @Override public void checkClientTrusted(X509Certificate[] chain, String authType) throws CertificateException {
            throw new CertificateException("Client authentication is unavailable.");
        }
        @Override public void checkServerTrusted(X509Certificate[] chain, String authType) throws CertificateException {
            if (chain == null || chain.length == 0) throw new CertificateException("Missing device certificate.");
            try {
                chain[0].checkValidity();
                fingerprint = Wire.hex(Wire.sha256(chain[0].getEncoded()));
                if (!expected.isEmpty() && !expected.equals(fingerprint)) throw new CertificateException("The selected device's identity changed.");
                // Initial pairing confirms this certificate through J-PAKE before the phone accepts a session token.
            } catch (Exception e) {
                throw e instanceof CertificateException cert ? cert : new CertificateException(e);
            }
        }
        @Override public X509Certificate[] getAcceptedIssuers() { return new X509Certificate[0]; }
    }

    static final class MissingInvitation extends IOException implements UiError {
        @Override public String text(android.content.Context context) { return context.getString(R.string.relay_session_unavailable); }
    }

    // Conscrypt needs a real socket. The loopback pair carries only the inner TLS records.
    static final class RelayPipe extends WebSocketListener implements Closeable {
        private final CountDownLatch ready = new CountDownLatch(1);
        private final ArrayBlockingQueue<ByteString> received = new ArrayBlockingQueue<>(128);
        private final WebSocket websocket;
        private final boolean waitForReady;
        private volatile boolean accepted, peerClosed, closed, missingInvitation;
        private volatile Socket back;

        RelayPipe(WebSocket.Factory http, Request request, boolean waitForReady) {
            this.waitForReady = waitForReady;
            websocket = http.newWebSocket(request, this);
        }

        Socket open() throws Exception {
            if (!ready.await(TIMEOUT_MS, TimeUnit.MILLISECONDS) || !accepted || closed) {
                if (missingInvitation) throw new MissingInvitation();
                throw new UiError.Io(R.string.relay_session_unavailable);
            }
            InetAddress local = InetAddress.getByName("127.0.0.1");
            try (ServerSocket listener = new ServerSocket(0, 1, local)) {
                listener.setSoTimeout(2000);
                Socket front = new Socket(local, listener.getLocalPort());
                try {
                    back = listener.accept();
                    if (back.getPort() != front.getLocalPort()) throw new IOException("Invalid local relay pipe.");
                    back.setTcpNoDelay(true);
                    back.setSoTimeout(TIMEOUT_MS + 2000);
                    new Thread(this::send, "rd-relay-send").start();
                    new Thread(this::receive, "rd-relay-receive").start();
                    return front;
                } catch (Exception e) { DesktopTransport.close(front); throw e; }
            }
        }

        private void send() {
            try {
                byte[] buffer = new byte[RECORD];
                var input = back.getInputStream();
                while (!closed) {
                    int count;
                    try { count = input.read(buffer); }
                    catch (java.net.SocketTimeoutException idle) { continue; }
                    if (count < 0) {
                        websocket.close(1000, null);
                        return;
                    }
                    long until = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
                    while (websocket.queueSize() > 2L * 1024 * 1024 && !closed) {
                        if (System.nanoTime() >= until) throw new UiError.Io(R.string.relay_send_timeout);
                        Thread.sleep(10);
                    }
                    if (!websocket.send(ByteString.of(buffer, 0, count))) break;
                }
            } catch (Exception ignored) { /* Closing the pipe releases the other direction. */ }
            close();
        }

        private void receive() {
            try {
                var output = back.getOutputStream();
                while (!closed) {
                    ByteString packet = received.poll(1, TimeUnit.SECONDS);
                    if (packet != null) packet.write(output);
                    else if (peerClosed && received.isEmpty()) break;
                }
            } catch (Exception ignored) {
            } finally { close(); }
        }

        @Override public void onOpen(WebSocket ws, Response response) {
            if (!waitForReady) accept();
        }

        @Override public void onMessage(WebSocket ws, String text) {
            if (waitForReady && !accepted && "ready".equals(text)) accept();
            else close();
        }
        private void accept() { accepted = true; ready.countDown(); }
        @Override public void onMessage(WebSocket ws, ByteString data) {
            if (!accepted || data.size() < 1 || data.size() > RECORD || !received.offer(data)) close();
        }
        @Override public void onFailure(WebSocket ws, Throwable error, Response response) {
            missingInvitation = waitForReady && !accepted && response != null && response.code() == 404;
            fail(ws);
        }
        @Override public void onClosing(WebSocket ws, int code, String reason) {
            if (!accepted) { fail(ws); return; }
            peerClosed = true;
            ws.close(1000, null);
        }

        private void fail(WebSocket ws) {
            closed = true;
            ready.countDown();
            ws.cancel();
            DesktopTransport.close(back);
        }

        @Override public void close() { fail(websocket); }
    }

    static void close(Closeable item) {
        if (item != null) try { item.close(); } catch (IOException ignored) {}
    }
}
