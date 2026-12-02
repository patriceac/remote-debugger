package com.patrice.remotedebugger;

import org.junit.Test;

import java.util.ArrayList;
import java.util.List;

import static org.junit.Assert.assertEquals;

public class InputQueueTest {
    @Test public void keepsNewestPendingMoveWithoutCrossingClicksOrSessions() {
        var queue = new InputQueue();
        var sent = new ArrayList<String>();
        var session = new Object();

        queue.offer(new InputQueue.Move(() -> sent.add("old"), session, 1));
        queue.offer(new InputQueue.Move(() -> sent.add("before click"), session, 1));
        queue.offer(() -> sent.add("click"));
        queue.offer(new InputQueue.Move(() -> sent.add("after click"), session, 1));
        queue.offer(new InputQueue.Move(() -> sent.add("new viewer"), session, 2));
        queue.offer(new InputQueue.Move(() -> sent.add("new session"), new Object(), 2));

        while (!queue.isEmpty()) queue.remove().run();
        assertEquals(List.of("before click", "click", "after click", "new viewer", "new session"), sent);
    }
}
