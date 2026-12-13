package com.patrice.remotedebugger;

import okhttp3.Protocol;
import okhttp3.Request;
import okhttp3.Response;
import okhttp3.WebSocket;
import okio.ByteString;
import org.junit.Test;

import java.io.IOException;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertThrows;

public class RelayPipeTest {
    @Test public void onlyControllerHandshake404SignalsMissingInvitation() {
        var request = new Request.Builder().url("https://fixture.invalid").build();
        var socket = new TestSocket(request);
        for (boolean controller : new boolean[]{true, false}) {
            for (int code : new int[]{404, 503}) {
                var response = new Response.Builder().request(request).protocol(Protocol.HTTP_1_1).code(code).message("Failed").build();
                try (var pipe = new DesktopTransport.RelayPipe((ignored, listener) -> socket, request, controller)) {
                    pipe.onFailure(socket, new IOException(), response);
                    var error = assertThrows(IOException.class, pipe::open);
                    assertEquals(controller && code == 404, error instanceof DesktopTransport.MissingInvitation);
                }
            }
        }
    }

    @Test public void receiverAcceptsFramesAfterUpgradeAndControllerWaitsForReady() throws Exception {
        var request = new Request.Builder().url("https://fixture.invalid").build();
        var response = new Response.Builder().request(request).protocol(Protocol.HTTP_1_1)
                .code(101).message("Switching protocols").build();
        var socket = new TestSocket(request);
        byte[] frame = {22, 3, 3};
        for (boolean controller : new boolean[]{true, false}) {
            try (var pipe = new DesktopTransport.RelayPipe((ignored, listener) -> socket, request, controller)) {
                pipe.onOpen(socket, response);
                if (controller) pipe.onMessage(socket, "ready");
                pipe.onMessage(socket, ByteString.of(frame));
                pipe.onClosing(socket, 1000, "");
                try (var local = pipe.open()) {
                    local.setSoTimeout(2000);
                    assertArrayEquals(frame, local.getInputStream().readNBytes(frame.length));
                    assertEquals(-1, local.getInputStream().read());
                }
            }
        }
    }

    private record TestSocket(Request request) implements WebSocket {
        @Override public long queueSize() { return 0; }
        @Override public boolean send(String text) { return true; }
        @Override public boolean send(ByteString data) { return true; }
        @Override public boolean close(int code, String reason) { return true; }
        @Override public void cancel() {}
    }
}
