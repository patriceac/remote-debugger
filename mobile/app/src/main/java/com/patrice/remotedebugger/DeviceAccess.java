package com.patrice.remotedebugger;

import android.content.Context;

import java.io.IOException;
import java.util.Locale;
import java.util.concurrent.TimeUnit;

import okhttp3.MediaType;
import okhttp3.OkHttpClient;
import okhttp3.Request;
import okhttp3.RequestBody;

/** A fresh decision is mandatory for each new private session, including direct routes. */
final class DeviceAccess {
    static final long INTERVAL_MS = 10_000, GRACE_MS = 25_000;
    private static final OkHttpClient HTTP = new OkHttpClient.Builder()
            .followRedirects(false).followSslRedirects(false).retryOnConnectionFailure(false)
            .callTimeout(3, TimeUnit.SECONDS).build();

    static final class Denied extends IOException implements UiError {
        final boolean own, revoked;
        Denied(boolean own, boolean revoked) { this.own = own; this.revoked = revoked; }
        @Override public String text(Context context) { return context.getString(R.string.device_unpaired); }
    }

    static void decision(int status, boolean own, boolean mobile) throws IOException {
        if (status == 204) return;
        // A 403 concerns the delegated controller. Only the exact receiver's 410 revokes its enrollment.
        if (status == 410 || status == 403 && mobile) throw new Denied(status == 410 && own, status == 410);
        throw new UiError.Io(R.string.relay_http_error, status);
    }

    static void require(PhoneAccess.Relay relay, String fingerprint, boolean mobile, boolean own) throws IOException {
        if (!Wire.hashValue(fingerprint)) throw new UiError.Io(R.string.remote_identity_unverified);
        var body = Wire.json("fingerprint", fingerprint.toUpperCase(Locale.ROOT), "mobile", mobile);
        var request = new Request.Builder().url(relay.origin().resolve("/v1/access").toString())
                .header("Authorization", "Bearer " + relay.accessKey()).header("Cache-Control", "no-store")
                .post(RequestBody.create(Wire.utf8(body.toString()), MediaType.get("application/json"))).build();
        try (var result = HTTP.newCall(request).execute()) {
            decision(result.code(), own, mobile);
        }
    }
}
