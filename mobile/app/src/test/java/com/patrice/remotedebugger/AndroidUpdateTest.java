package com.patrice.remotedebugger;

import android.Manifest;
import android.content.pm.PackageInfo;
import android.content.pm.PackageInstaller;
import android.content.pm.PackageManager;
import android.content.pm.Signature;
import android.content.pm.SigningInfo;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.Arrays;

import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34)
public class AndroidUpdateTest {
    private static PackageInfo apk(int version, String signer) {
        var info = new PackageInfo();
        info.packageName = "com.patrice.remotedebugger";
        info.setLongVersionCode(version);
        info.versionName = "0.6." + version;
        info.signingInfo = new SigningInfo();
        shadowOf(info.signingInfo).setSignatures(new Signature[]{new Signature(Wire.utf8(signer))});
        return info;
    }

    @Test public void requestsSilentUpdatesForItsOwnPackage() throws Exception {
        var app = RuntimeEnvironment.getApplication();
        var params = UpdateInstaller.selfUpdateParams(app);
        assertEquals(app.getPackageName(), ReflectionHelpers.getField(params, "appPackageName"));
        assertEquals(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED,
                (int) ReflectionHelpers.getField(params, "requireUserAction"));
        var installed = app.getPackageManager().getPackageInfo(app.getPackageName(),
                PackageManager.PackageInfoFlags.of(PackageManager.GET_PERMISSIONS));
        assertTrue(Arrays.asList(installed.requestedPermissions).contains(Manifest.permission.UPDATE_PACKAGES_WITHOUT_USER_ACTION));
    }

    @Test public void onlyAcceptsTheAdvertisedNewerReleaseFromTheInstalledSigner() {
        var installed = apk(63, "original");
        var candidate = apk(64, "original");
        assertTrue(AndroidUpdate.matches(installed, candidate, 64, "0.6.64"));
        assertFalse(AndroidUpdate.matches(installed, installed, 63, "0.6.63"));
        assertFalse(AndroidUpdate.matches(installed, apk(64, "other"), 64, "0.6.64"));
        assertFalse(AndroidUpdate.matches(installed, candidate, 65, "0.6.65"));
        candidate.packageName = "other.app";
        assertFalse(AndroidUpdate.matches(installed, candidate, 64, "0.6.64"));
    }
}
