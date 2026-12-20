package com.patrice.remotedebugger;

import android.content.Context;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;

import org.json.JSONObject;

import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.util.Arrays;
import java.util.concurrent.TimeUnit;

import okhttp3.OkHttpClient;
import okhttp3.Request;

final class AndroidUpdate {
    private static final OkHttpClient HTTP = new OkHttpClient.Builder()
            .followRedirects(false).followSslRedirects(false).connectTimeout(5, TimeUnit.SECONDS)
            .readTimeout(8, TimeUnit.SECONDS).callTimeout(25, TimeUnit.SECONDS).build();

    record Release(String version, File apk) {}

    static Release check(Context context, PhoneAccess.Relay relay) throws Exception {
        if (relay == null || !"https".equals(relay.origin().getScheme())) throw new IOException("Update unavailable");
        var metadata = new JSONObject(new String(get(relay, "latest.json", 4096), StandardCharsets.UTF_8));
        var manager = context.getPackageManager();
        var flags = PackageManager.PackageInfoFlags.of(PackageManager.GET_SIGNING_CERTIFICATES);
        var installed = manager.getPackageInfo(context.getPackageName(), flags);
        long version = metadata.getLong("versionCode");
        if (version <= installed.getLongVersionCode()) return null;
        long size = metadata.getLong("size");
        String hash = metadata.getString("sha256");
        if (size < 1 || size > 16 * 1024 * 1024 || !Wire.hashValue(hash)) throw new IOException("Invalid update metadata");
        byte[] bytes = get(relay, "latest.apk", (int) size);
        if (bytes.length != size || !hash.equalsIgnoreCase(Wire.hex(Wire.sha256(bytes))))
            throw new IOException("Update checksum mismatch");

        var dir = Files.createDirectories(context.getCacheDir().toPath().resolve("updates"));
        var staged = Files.createTempFile(dir, "pending-", ".apk");
        try {
            Files.write(staged, bytes);
            var candidate = manager.getPackageArchiveInfo(staged.toString(), flags);
            if (!matches(installed, candidate, version, metadata.getString("versionName")))
                throw new IOException("Update identity mismatch");
            return new Release(candidate.versionName, Files.move(staged, dir.resolve("RemoteDebugger.apk"),
                    StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING).toFile());
        } finally { Files.deleteIfExists(staged); }
    }

    static boolean matches(PackageInfo installed, PackageInfo candidate, long version, String name) {
        if (candidate == null || candidate.signingInfo == null || installed.signingInfo == null ||
                !installed.packageName.equals(candidate.packageName) || version <= installed.getLongVersionCode() ||
                candidate.getLongVersionCode() != version || !name.equals(candidate.versionName)) return false;
        var trusted = installed.signingInfo.getApkContentsSigners();
        return trusted != null && trusted.length > 0 && Arrays.equals(trusted, candidate.signingInfo.getApkContentsSigners());
    }

    private static byte[] get(PhoneAccess.Relay relay, String file, int limit) throws IOException {
        var request = new Request.Builder().url(relay.origin().resolve("/v1/android/" + file).toString())
                .header("Authorization", "Bearer " + relay.accessKey()).build();
        try (var response = HTTP.newCall(request).execute()) {
            var body = response.body();
            if (response.code() != 200 || body == null || body.contentLength() > limit) throw new IOException("Update unavailable");
            byte[] data = body.byteStream().readNBytes(limit + 1);
            if (data.length > limit) throw new IOException("Oversized update");
            return data;
        }
    }
}
