package com.patrice.remotedebugger;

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

        assertEquals("Refreshing devices", loading.getContentDescription());
        assertEquals(Animation.INFINITE, loading.getChildAt(0).getAnimation().getRepeatCount());
    }
}
