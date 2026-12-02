package com.patrice.remotedebugger;

import org.junit.Test;

import static org.junit.Assert.*;

public class TouchSetupTest {
    @Test public void setupIsOfferedOnFirstRunAndWhenAReceiverNeedsItAgain() {
        assertTrue(TouchSetup.shouldOffer(false, false, false));
        assertFalse(TouchSetup.shouldOffer(true, false, false));
        assertTrue(TouchSetup.shouldOffer(true, true, false));
        assertFalse(TouchSetup.shouldOffer(true, true, true));
        assertFalse(TouchSetup.shouldOffer(false, false, true));
    }
}
