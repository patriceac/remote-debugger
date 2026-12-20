package com.patrice.remotedebugger;

import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;

import java.io.File;
import java.io.IOException;
import java.nio.file.Files;

public final class UpdateInstaller extends BroadcastReceiver {
    static PackageInstaller.SessionParams selfUpdateParams(Context context) {
        var params = new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setAppPackageName(context.getPackageName());
        params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
        return params;
    }

    static void request(Context context, File apk) throws IOException {
        var installer = context.getPackageManager().getPackageInstaller();
        int id = installer.createSession(selfUpdateParams(context));
        try (var session = installer.openSession(id)) {
            try (var output = session.openWrite("base.apk", 0, apk.length())) {
                Files.copy(apk.toPath(), output);
                session.fsync(output);
            }
            var callback = PendingIntent.getBroadcast(context, id, new Intent(context, UpdateInstaller.class),
                    PendingIntent.FLAG_MUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            session.commit(callback.getIntentSender());
        } catch (IOException | RuntimeException error) {
            installer.abandonSession(id);
            throw error;
        } finally {
            apk.delete();
        }
    }

    @Override public void onReceive(Context context, Intent result) {
        if (result.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)
                != PackageInstaller.STATUS_PENDING_USER_ACTION) return;
        var confirm = result.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class);
        if (confirm != null) context.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
    }
}
