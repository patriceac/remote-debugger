package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.json.JSONObject;
import org.junit.Test;

import java.io.IOException;
import java.net.Socket;
import java.security.KeyPairGenerator;
import java.security.Signature;
import java.security.interfaces.RSAPublicKey;
import java.util.Base64;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;

import okhttp3.HttpUrl;

import static org.junit.Assert.*;

public class ChatGptAuthTest {
    @Test public void loopbackBindsTheBrowserAttemptAndStopsOnDeniedConsent() throws Exception {
        try (var flow = new ChatGptAuthFlow()) {
            var opened = new CompletableFuture<HttpUrl>();
            var result = CompletableFuture.supplyAsync(() -> assertThrows(ChatGptAuth.PlanDenied.class,
                    () -> flow.authorize("urn:uuid:test", new JSONObject(), "Return", url -> opened.complete(HttpUrl.get(url)))));
            var url = opened.get(5, TimeUnit.SECONDS);
            assertEquals("dynamic_agent_client", url.queryParameter("client_id"));
            assertEquals("Remote Debugger", url.queryParameter("agent_name_hint"));
            assertEquals("S256", url.queryParameter("code_challenge_method"));
            assertTrue(url.queryParameter("scope").contains("chatgpt.tokens.use.direct"));
            var callback = HttpUrl.get(url.queryParameter("redirect_uri"));
            assertEquals("127.0.0.1", callback.host());
            for (String state : new String[]{"wrong", url.queryParameter("state")}) {
                try (var socket = new Socket(callback.host(), callback.port())) {
                    socket.setSoTimeout(2000);
                    socket.getOutputStream().write(Wire.utf8("GET " + callback.encodedPath() + "?error=access_denied&state="
                            + state + " HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"));
                    assertTrue(socket.getInputStream().readAllBytes().length > 0);
                }
            }
            assertNotNull(result.get(5, TimeUnit.SECONDS));
        }
    }

    @Test public void registrationRequiresIssuedClientAndReauthorizationCannotChangeIt() throws Exception {
        String path = "/auth/callback?state=ok&code=c";
        assertThrows(IOException.class, () -> ChatGptAuthFlow.callback(path, "ok", ""));
        assertThrows(IOException.class, () -> ChatGptAuthFlow.callback(path + "&client_id=other", "ok", "saved"));
        assertEquals("saved", ChatGptAuthFlow.callback(path, "ok", "saved").client());
        var saved = Wire.json("client_id", "saved", "scope", "openid", "id_token", "hint");
        var url = new ChatGptAuthFlow().url("host", saved, "http://127.0.0.1:1455/auth/callback");
        assertNull(url.queryParameter("agent_name_hint"));
        assertEquals("saved", url.queryParameter("client_id"));
        assertEquals("consent", url.queryParameter("prompt"));
        assertFalse(ChatGptAuthFlow.allowed(saved));
        var token = Wire.json("scope", "chatgpt.tokens.use.direct resource.invoke", "token_type", "Bearer",
                "access_token", "a", "refresh_token", "r", "expires_in", 3600);
        var approved = ChatGptAuthFlow.credentials(saved, token);
        assertTrue(ChatGptAuthFlow.allowed(approved));
        token.remove("scope");
        var renewed = ChatGptAuthFlow.credentials(approved, token.put("refresh_token", "rotated"));
        assertEquals("rotated", renewed.getString("refresh_token"));
        assertTrue(ChatGptAuthFlow.allowed(renewed));
        assertEquals("r", approved.getString("refresh_token"));
    }

    @Test public void onlySignedIdentityForTheExpectedClientAndNonceIsAccepted() throws Exception {
        var key = KeyPairGenerator.getInstance("RSA").generateKeyPair();
        var publicKey = (RSAPublicKey) key.getPublic();
        var encoder = Base64.getUrlEncoder().withoutPadding();
        var jwks = new JSONArray().put(Wire.json("kid", "1", "kty", "RSA", "e", "AQAB",
                "n", encoder.encodeToString(publicKey.getModulus().toByteArray())));
        String data = encoder.encodeToString(Wire.utf8(Wire.json("alg", "RS256", "kid", "1").toString())) + "."
                + encoder.encodeToString(Wire.utf8(Wire.json("iss", "https://auth.openai.com", "aud", "app",
                "nonce", "nonce", "sub", "account", "exp", System.currentTimeMillis() / 1000 + 60).toString()));
        Signature signer = Signature.getInstance("SHA256withRSA");
        signer.initSign(key.getPrivate());
        signer.update(Wire.utf8(data));
        byte[] signature = signer.sign();
        String id = data + "." + encoder.encodeToString(signature);
        assertEquals("account", ChatGptAuthFlow.verify(id, "app", "nonce", jwks).getString("sub"));
        assertThrows(IOException.class, () -> ChatGptAuthFlow.verify(id, "other", "nonce", jwks));
        assertThrows(IOException.class, () -> ChatGptAuthFlow.verify(id, "app", "other", jwks));
        signature[0] ^= 1;
        assertThrows(IOException.class, () -> ChatGptAuthFlow.verify(
                data + "." + encoder.encodeToString(signature), "app", "nonce", jwks));
    }
}
