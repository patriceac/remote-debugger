package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.json.JSONObject;
import org.junit.Test;

import java.io.InterruptedIOException;
import java.util.ArrayList;

import okhttp3.OkHttpClient;
import okhttp3.Protocol;
import okhttp3.Response;
import okhttp3.ResponseBody;
import okio.Buffer;

import static org.junit.Assert.*;

public class ChatGptResponsesTest {
    private static final String MODELS = """
            {"models":[{"slug":"hidden","visibility":"hide"},{"slug":"text","visibility":"list","input_modalities":["text"]},
                       {"slug":"vision","visibility":"list","input_modalities":["text","image"]}]}
            """;
    private static final String CALL = """
            {"type":"function_call","namespace":"remote","name":"remote_action","call_id":"c1","arguments":"{}"}
            """.trim();
    private static final JSONObject TOOL = Wire.json("type", "function", "name", "remote_action");

    static String completed(String items) {
        return "event: response.completed\r\ndata: {\"type\":\"response.completed\",\r\n"
                + "data: \"response\":{\"status\":\"completed\",\"output\":[" + items + "]}}\r\n\r\n";
    }

    static ChatGptResponses fixture(ArrayList<JSONObject> requests, String... streams) {
        var client = new OkHttpClient.Builder().addInterceptor(chain -> {
            var request = chain.request();
            assertEquals("api.openai.com", request.url().host());
            assertEquals("Bearer test", request.header("Authorization"));
            String body = MODELS;
            if (!request.url().encodedPath().equals("/v1/models")) {
                assertEquals("/v1/responses", request.url().encodedPath());
                var buffer = new Buffer();
                request.body().writeTo(buffer);
                body = streams[requests.size()];
                try { requests.add(new JSONObject(buffer.readUtf8())); }
                catch (org.json.JSONException e) { throw new AssertionError(e); }
            }
            return new Response.Builder().request(request).protocol(Protocol.HTTP_1_1).code(200).message("OK")
                    .body(ResponseBody.create(body, null)).build();
        }).build();
        return new ChatGptResponses(refresh -> "test", client);
    }

    @Test public void planRequestsUseVisionNamespaceAndReplayStatelessHistory() throws Exception {
        var requests = new ArrayList<JSONObject>();
        var client = fixture(requests, completed("{\"type\":\"reasoning\",\"encrypted_content\":\"opaque\"}," + CALL),
                completed("{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Done\"}]}"));
        var input = new JSONArray().put(new JSONObject().put("role", "user").put("content", "Help"));
        var call = client.respond("guide", input, TOOL);
        assertEquals("c1", call.callId());
        assertEquals("{}", call.arguments());
        input.put(new JSONObject().put("type", "function_call_output").put("call_id", call.callId()).put("output", "OK"));
        var done = client.respond("guide", input, TOOL);
        assertNull(done.callId());
        assertEquals("Done", done.text());
        var body = requests.get(1);
        assertEquals("vision", body.getString("model"));
        assertTrue(body.getBoolean("stream"));
        assertFalse(body.getBoolean("store"));
        assertFalse(body.getBoolean("parallel_tool_calls"));
        var namespace = body.getJSONArray("tools").getJSONObject(0);
        assertEquals("remote", namespace.getString("name"));
        assertEquals("remote_action", namespace.getJSONArray("tools").getJSONObject(0).getString("name"));
        assertEquals("opaque", body.getJSONArray("input").getJSONObject(1).getString("encrypted_content"));
        assertEquals("c1", body.getJSONArray("input").getJSONObject(2).getString("call_id"));
    }

    @Test public void interruptedMismatchedOrMultipleCallsNeverReachTheController() {
        for (String stream : new String[]{"data: {\"type\":\"response.output_item.done\",\"item\":" + CALL + "}\n\n",
                completed(CALL.replace("\"remote\"", "\"other\"")), completed(CALL + "," + CALL)}) {
            var input = new JSONArray();
            var client = fixture(new ArrayList<>(), stream);
            var failure = assertThrows(ChatGptResponses.Failure.class, () -> client.respond("guide", input, TOOL));
            assertEquals(ChatGptResponses.Reason.INVALID_REPLY, failure.reason);
            assertEquals(0, input.length());
        }
    }

    @Test public void latePlanLimitStopsBeforeAnActionAndCancellationBlocksNewRequests() {
        var client = fixture(new ArrayList<>(), "data: {\"type\":\"response.output_item.done\",\"item\":" + CALL + "}\n\n"
                + "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"sensitive\","
                + "\"code\":\"subscription_sharing_usage_limit_exceeded\"}}}\n\n");
        var failure = assertThrows(ChatGptResponses.Failure.class, () -> client.respond("guide", new JSONArray(), TOOL));
        assertEquals(ChatGptResponses.Reason.LIMIT, failure.reason);
        assertFalse(failure.toString().contains("sensitive"));
        client.cancel();
        assertThrows(InterruptedIOException.class, () -> client.respond("guide", new JSONArray(), TOOL));
    }
}
