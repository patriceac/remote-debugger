package com.patrice.remotedebugger;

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
public class PhoneNavigationTest {
    @Test public void buttonsNavigateRemotelyAndHoldingTasksExitsLocally() {
        var actions = new ArrayList<String>();
        var ui = new MobileUi(RuntimeEnvironment.getApplication());
        var bar = ui.phoneNavigation(actions::add, () -> actions.add("exit"));

        assertEquals(3, bar.getChildCount());
        for (int i = 0; i < bar.getChildCount(); i++) assertTrue(bar.getChildAt(i).performClick());
        assertTrue(bar.getChildAt(2).performLongClick());
        assertEquals(List.of("back", "home", "overview", "exit"), actions);
    }
}
