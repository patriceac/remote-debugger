package com.patrice.remotedebugger;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.util.Objects;
import java.util.UUID;
import java.util.function.Consumer;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** Separate from device enrollment. A registration belongs to one ChatGPT account and workspace. */
final class ChatGptAuth {
    static final class SignInRequired extends IOException {}
    static final class PlanDenied extends IOException {}

    private static final String ALIAS = "remote-debugger-chatgpt";
    private static final Object STORE = new Object(), REFRESH = new Object();
    private final SharedPreferences preferences;
    private volatile ChatGptAuthFlow pending;
    private String encrypted;
    private JSONObject cached = new JSONObject();

    ChatGptAuth(Context context) {
        preferences = context.getSharedPreferences(ALIAS, Context.MODE_PRIVATE);
    }

    boolean signedIn() {
        synchronized (STORE) { return ChatGptAuthFlow.allowed(active()); }
    }

    String account() {
        synchronized (STORE) {
            return active().has("id_token") ? label(active(), selected()) : "";
        }
    }

    boolean firstUse() {
        synchronized (STORE) {
            // Registration slots are stable across sign-outs. Never put an email or token in a preference key.
            String key = "welcomed-" + selected();
            if (!signedIn() || preferences.getBoolean(key, false)) return false;
            preferences.edit().putBoolean(key, true).apply();
            return true;
        }
    }

    String[] accounts() {
        synchronized (STORE) {
            JSONArray profiles = profiles();
            String[] labels = new String[profiles.length()];
            for (int i = 0; i < labels.length; i++) labels[i] = label(profiles.optJSONObject(i), i);
            return labels;
        }
    }

    private String label(JSONObject profile, int index) {
        return profile.optString("email", "ChatGPT") + (profiles().length() > 1 ? " · " + (index + 1) : "");
    }

    void signIn(Activity activity, Consumer<Throwable> finished) { signIn(activity, false, finished); }

    void signIn(Activity activity, boolean anotherAccount, Consumer<Throwable> finished) {
        synchronized (STORE) { signIn(activity, anotherAccount ? -1 : selected(), finished); }
    }

    void signIn(Activity activity, int index, Consumer<Throwable> finished) {
        cancelSignIn();
        var flow = new ChatGptAuthFlow();
        pending = flow;
        new Thread(() -> {
            Throwable result = null;
            try (flow) {
                String host;
                JSONObject previous;
                synchronized (STORE) {
                    if (pending != flow) return;
                    host = preferences.getString("host", null);
                    if (host == null) {
                        host = "urn:uuid:" + UUID.randomUUID();
                        if (!preferences.edit().putString("host", host).commit()) throw new IOException();
                    }
                    previous = index < 0 ? new JSONObject() : profiles().getJSONObject(index);
                }
                var profile = flow.authorize(host, previous, activity.getString(R.string.chatgpt_return),
                        url -> activity.runOnUiThread(() -> {
                            if (pending != flow) return;
                            try { activity.startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(url))
                                    .addCategory(Intent.CATEGORY_BROWSABLE)); }
                            catch (RuntimeException unavailable) { flow.close(); }
                        }));
                synchronized (STORE) {
                    if (pending == flow) {
                        save(profile);
                        if (!ChatGptAuthFlow.allowed(profile)) throw new PlanDenied();
                    } else {
                        revoke(profile, null);
                        return;
                    }
                }
            } catch (Exception error) {
                // Never pass browser URLs, codes, token responses or JSON decoding errors to the UI.
                result = error instanceof SignInRequired || error instanceof PlanDenied ? error : new IOException();
            }
            Throwable failure = result;
            activity.runOnUiThread(() -> {
                if (pending != flow) return;
                pending = null;
                finished.accept(failure);
            });
        }, "ChatGPT sign-in").start();
    }

    void cancelSignIn() {
        synchronized (STORE) {
            var old = pending;
            pending = null;
            if (old != null) old.close();
        }
    }

    String accessToken(boolean forceRefresh) throws IOException {
        // Serialize rotating grants even across activity recreation. Never block sign-out on the network.
        synchronized (REFRESH) {
            JSONObject before;
            synchronized (STORE) {
                before = active();
                if (!before.has("id_token")) throw new SignInRequired();
                if (!ChatGptAuthFlow.allowed(before)) throw new PlanDenied();
                if (!forceRefresh && before.optLong("expires") > System.currentTimeMillis() + 60000)
                    return before.optString("access_token");
            }
            try {
                JSONObject updated = ChatGptAuthFlow.refresh(before);
                synchronized (STORE) {
                    if (active() != before) {
                        revoke(updated, null);
                        throw new SignInRequired();
                    }
                    save(updated);
                    if (!ChatGptAuthFlow.allowed(updated)) throw new PlanDenied();
                    return updated.optString("access_token");
                }
            } catch (SignInRequired | PlanDenied invalid) {
                synchronized (STORE) {
                    if (active() == before) clear(before, invalid instanceof PlanDenied);
                }
                throw invalid;
            } catch (Exception error) { throw new IOException(); }
        }
    }

    void signOut() { signOut(null); }

    void signOut(Consumer<Boolean> revoked) {
        synchronized (STORE) {
            cancelSignIn();
            var profile = active();
            if (profile.has("client_id")) clear(profile, false);
            revoke(profile, revoked);
        }
    }

    private static void revoke(JSONObject profile, Consumer<Boolean> callback) {
        new Thread(() -> {
            boolean ok = ChatGptAuthFlow.revoke(profile);
            if (callback != null) new Handler(Looper.getMainLooper()).post(() -> callback.accept(ok));
        }, "ChatGPT sign-out").start();
    }

    // Keep only the registration after sign-out, so the next sign-in reuses its plan limits.
    private void clear(JSONObject profile, boolean reconsent) {
        try {
            save(Wire.json("client_id", profile.getString("client_id"), "sub", profile.getString("sub"),
                    "email", profile.optString("email"), "scope", reconsent ? "" : null));
        } catch (Exception storageFailure) {
            preferences.edit().remove("profiles").apply();
        }
    }

    private int selected() { profiles(); return cached.optInt("selected", -1); }

    private JSONObject active() {
        var profile = profiles().optJSONObject(selected());
        return profile == null ? new JSONObject() : profile;
    }

    // STORE protects the in-memory snapshot. Reload when another activity has changed the record.
    private JSONArray profiles() {
        String value = preferences.getString("profiles", null);
        if (value == null) {
            if (encrypted != null) { cached = new JSONObject(); encrypted = null; }
        } else if (!Objects.equals(value, encrypted)) {
            try {
                String[] parts = value.split("\\.");
                Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
                cipher.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, Wire.unbase64(parts[0])));
                cached = new JSONObject(new String(cipher.doFinal(Wire.unbase64(parts[1])), StandardCharsets.UTF_8));
            } catch (Exception unavailable) { cached = new JSONObject(); }
            encrypted = value;
        }
        var list = cached.optJSONArray("profiles");
        return list != null ? list : new JSONArray();
    }

    private void save(JSONObject profile) throws Exception {
        JSONArray profiles = profiles(), list = new JSONArray();
        int selected = profiles.length();
        for (int i = 0; i < profiles.length(); i++) {
            JSONObject old = profiles.getJSONObject(i);
            if (old.getString("client_id").equals(profile.getString("client_id"))) {
                if (!old.getString("sub").equals(profile.getString("sub"))) throw new IOException();
                selected = i;
            }
            list.put(i == selected ? profile : old);
        }
        if (selected == profiles.length()) list.put(profile);
        var next = Wire.json("selected", selected, "profiles", list);
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.ENCRYPT_MODE, key());
        String value = Wire.base64(cipher.getIV()) + "." + Wire.base64(cipher.doFinal(Wire.utf8(next.toString())));
        if (!preferences.edit().putString("profiles", value).commit()) throw new IOException();
        cached = next;
        encrypted = value;
    }

    private static SecretKey key() throws Exception {
        var keys = KeyStore.getInstance("AndroidKeyStore");
        keys.load(null);
        if (keys.containsAlias(ALIAS)) return (SecretKey) keys.getKey(ALIAS, null);
        var generator = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256).setBlockModes("GCM").setEncryptionPaddings("NoPadding").build());
        return generator.generateKey();
    }
}
