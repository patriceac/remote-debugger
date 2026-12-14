package com.patrice.remotedebugger;

import android.content.Context;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.util.ArrayList;
import java.util.List;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, manifest = Config.NONE)
public class ScreenLockTest {
    @Test public void preferenceFollowsTheVerifiedDeviceAndDefaultsOff() {
        var prefs = RuntimeEnvironment.getApplication().getSharedPreferences("lock", Context.MODE_PRIVATE);
        var first = new ScreenLock(prefs, "AB".repeat(32));
        assertFalse(first.enabled());
        first.setEnabled(true);
        assertTrue(new ScreenLock(prefs, "ab".repeat(32)).enabled());
        assertFalse(new ScreenLock(prefs, "EF".repeat(32)).enabled());
        first.setEnabled(false);
        assertFalse(first.enabled());
    }

    @Test public void oldReceiverCannotSilentlyDisconnectWithoutLocking() throws Exception {
        var calls = new ArrayList<String>();
        ScreenLock.Request old = (operation, args) -> { calls.add(operation); return Wire.json(); };
        assertThrows(UiError.Io.class, () -> ScreenLock.send(old, "session.disconnect", true, false));
        assertEquals(List.of("session.heartbeat"), calls);
        assertThrows(UiError.Io.class, () -> ScreenLock.send(old, "screen.lock", true, true));
        ScreenLock.send(old, "session.end", false, false);
        assertEquals(List.of("session.heartbeat", "screen.lock", "session.end"), calls);
        for (String action : List.of("session.disconnect", "session.end")) {
            ScreenLock.send((operation, args) -> {
                assertEquals(action, operation);
                assertTrue(args.getBoolean("lockScreen"));
                return Wire.json("lockRequested", true);
            }, action, true, true);
        }
    }
}
