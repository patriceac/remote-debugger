package com.patrice.remotedebugger;

import android.os.Build;
import android.provider.Settings;
import android.view.animation.Animation;
import android.widget.FrameLayout;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.util.concurrent.atomic.AtomicInteger;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, manifest = Config.NONE)
public class DeviceRefreshTest {
    @Test public void phoneNameFollowsAndroidRenamesAndFallsBackToTheModel() {
        var app = RuntimeEnvironment.getApplication();
        var resolver = app.getContentResolver();
        Settings.Global.putString(resolver, Settings.Global.DEVICE_NAME, "Work phone");
        assertEquals("Work phone", PhoneReceiveService.deviceName(app));
        Settings.Global.putString(resolver, Settings.Global.DEVICE_NAME, "My phone");
        assertEquals("My phone", PhoneReceiveService.deviceName(app));
        Settings.Global.putString(resolver, Settings.Global.DEVICE_NAME, "  ");
        assertEquals(Build.MODEL, PhoneReceiveService.deviceName(app));
    }

    @Test public void refreshIsDueFiveMinutesAfterTheLastScanWhileDevicesIsOpen() {
        long fiveMinutes = 300_000;
        assertFalse(MainActivity.devicesRefreshDue(true, false, 0, fiveMinutes - 1));
        assertFalse(MainActivity.devicesRefreshDue(false, false, 0, fiveMinutes));
        assertTrue(MainActivity.devicesRefreshDue(true, false, 0, fiveMinutes));

        long manualRefresh = fiveMinutes - 1;
        assertFalse(MainActivity.devicesRefreshDue(true, false, manualRefresh, fiveMinutes));
        assertTrue(MainActivity.devicesRefreshDue(true, false, manualRefresh, manualRefresh + fiveMinutes));
    }

    @Test public void reconnectingViewerRechecksTheInvitationEvenAfterADirectDisconnect() {
        assertFalse(MainActivity.devicesRefreshDue(false, true, 1000, 15_999));
        assertTrue(MainActivity.devicesRefreshDue(false, true, 1000, 16_000));
        assertFalse(MainActivity.devicesRefreshDue(false, false, 1000, 16_000));
    }

    @Test public void searchIndicatorOccupiesTheRefreshSlotAndIgnoresTaps() {
        var ui = new MobileUi(RuntimeEnvironment.getApplication());
        var layout = ui.column();
        var taps = new AtomicInteger();
        var idle = ui.refreshButton(false, taps::incrementAndGet);
        var loading = (FrameLayout) ui.refreshButton(true, taps::incrementAndGet);
        ui.title(layout, "Devices", idle);
        ui.title(layout, "Devices", loading);

        assertEquals(idle.getLayoutParams().width, loading.getLayoutParams().width);
        assertEquals(idle.getLayoutParams().height, loading.getLayoutParams().height);
        assertTrue(idle.performClick());
        assertFalse(loading.performClick());
        assertEquals(1, taps.get());

        assertEquals(ui.context.getString(R.string.refreshing_devices), loading.getContentDescription());
        assertEquals(Animation.INFINITE, loading.getChildAt(0).getAnimation().getRepeatCount());
    }
}
