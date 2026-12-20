package com.patrice.remotedebugger;

import org.junit.Test;

import static org.junit.Assert.*;

public class ViewerVideoTest {
    @Test public void onlyFreshVideoUnlocksInputAndAnIdleNoticeCannotReviveAStalledStream() {
        var video = new ViewerVideo();
        video.idle(1);
        assertEquals(R.string.connecting, video.status(R.string.connecting, 1));
        assertEquals(R.string.waiting_for_screen, video.status(R.string.connected, 1));
        assertFalse(video.live(1));
        video.frame(2);
        video.idle(6002);
        assertTrue(video.live(10000));
        long stalled = 6002 + ViewerVideo.TIMEOUT_MS;
        video.idle(stalled);
        assertFalse(video.live(stalled));
        assertEquals(R.string.video_interrupted, video.status(R.string.connected, stalled));
        video.frame(stalled + 1);
        assertEquals(R.string.connected, video.status(R.string.connected, stalled + 1));
        video.reset(true);
        assertFalse(video.live(stalled + 2));
        assertEquals(R.string.video_interrupted, video.status(R.string.connected, stalled + 2));
    }
}
