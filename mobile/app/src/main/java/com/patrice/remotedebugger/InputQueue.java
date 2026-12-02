package com.patrice.remotedebugger;

import java.util.concurrent.LinkedBlockingDeque;

final class InputQueue extends LinkedBlockingDeque<Runnable> {
    InputQueue() { super(64); }

    record Move(Runnable send, Object session, int epoch) implements Runnable {
        @Override public void run() { send.run(); }
    }

    @Override public synchronized boolean offer(Runnable task) {
        // A click or key press between moves must see the preceding pointer position.
        if (task instanceof Move next && peekLast() instanceof Move previous
                && next.session() == previous.session() && next.epoch() == previous.epoch()) {
            removeLastOccurrence(previous);
        }
        return super.offer(task);
    }
}
