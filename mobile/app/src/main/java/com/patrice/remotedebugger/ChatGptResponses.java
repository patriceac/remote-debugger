package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.EOFException;
import java.io.IOException;
import java.io.InterruptedIOException;
import java.util.concurrent.TimeUnit;

import okhttp3.Call;
import okhttp3.MediaType;
import okhttp3.OkHttpClient;
import okhttp3.Request;
import okhttp3.RequestBody;
import okhttp3.Response;

/** One cancellable, stateless Responses conversation using the signed-in user's plan. */
final class ChatGptResponses {
    private static final String API = "https://api.openai.com/v1/";
    private static final int MAX_EVENT = 4 * 1024 * 1024;
    private static final OkHttpClient HTTP = new OkHttpClient.Builder()
            .followRedirects(false).followSslRedirects(false).retryOnConnectionFailure(false)
            .readTimeout(90, TimeUnit.SECONDS).callTimeout(2, TimeUnit.MINUTES).build();

    record Reply(String text, String callId, String arguments) {}
    enum Reason { SIGN_IN, RESTRICTED, LIMIT, UNAVAILABLE, UNSUPPORTED, INVALID_REPLY }

    static final class Failure extends IOException {
        final Reason reason;
        final int status;
        final String code, param, requestId;

        Failure(Reason reason) { this(reason, null, null); }

        Failure(Reason reason, Response response, JSONObject error) {
            super(reason.name());
            this.reason = reason;
            status = response == null ? 0 : response.code();
            requestId = response == null ? null : response.header("x-request-id");
            code = error == null ? null : error.optString("code", null);
            param = error == null ? null : error.optString("param", null);
        }
    }

    interface Tokens { String accessToken(boolean refresh) throws IOException; }
    private final Tokens tokens;
    private final Call.Factory http;
    private volatile Call active;
    private volatile boolean cancelled;
    private String model;

    ChatGptResponses(ChatGptAuth auth) { this(auth::accessToken, HTTP); }
    ChatGptResponses(Tokens tokens, Call.Factory http) {
        this.tokens = tokens;
        this.http = http;
    }

    void cancel() {
        cancelled = true;
        var call = active;
        if (call != null) call.cancel();
    }

    private void checkActive() throws InterruptedIOException {
        if (cancelled || Thread.currentThread().isInterrupted()) throw new InterruptedIOException();
    }

    Reply respond(String instructions, JSONArray input, JSONObject functionTool) throws IOException {
        try {
            if (model == null) {
                try (var response = execute(new Request.Builder().url(API + "models"))) {
                    model = selectModel(new JSONObject(response.peekBody(MAX_EVENT).string()).getJSONArray("models"));
                }
            }
            checkActive();
            var body = new JSONObject().put("model", model).put("instructions", instructions).put("input", input)
                    .put("stream", true).put("store", false).put("include", new JSONArray().put("reasoning.encrypted_content"));
            if (functionTool != null) {
                var namespace = new JSONObject().put("type", "namespace").put("name", "remote")
                        .put("description", "Interact with the currently shared device.")
                        .put("tools", new JSONArray().put(functionTool));
                body.put("tools", new JSONArray().put(namespace)).put("parallel_tool_calls", false);
            }
            var request = new Request.Builder().url(API + "responses").header("Accept", "text/event-stream")
                    .post(RequestBody.create(body.toString(), MediaType.get("application/json")));
            try (var response = execute(request)) {
                var output = completedOutput(response);
                checkActive();
                return reply(output, input, functionTool == null ? null : functionTool.getString("name"));
            }
        } catch (ChatGptAuth.SignInRequired e) {
            throw new Failure(Reason.SIGN_IN);
        } catch (ChatGptAuth.PlanDenied e) {
            throw new Failure(Reason.RESTRICTED);
        } catch (JSONException | EOFException e) {
            throw new Failure(Reason.INVALID_REPLY);
        } finally {
            active = null;
        }
    }

    private static String selectModel(JSONArray models) throws JSONException, Failure {
        String fallback = null;
        for (int i = 0; i < models.length(); i++) {
            var item = models.getJSONObject(i);
            if (!"list".equals(item.optString("visibility")) || !(item.opt("slug") instanceof String slug)
                    || slug.isBlank()) continue;
            var modes = item.optJSONArray("input_modalities");
            if (modes == null && fallback == null) fallback = slug;
            for (int j = 0; modes != null && j < modes.length(); j++)
                if ("image".equals(modes.optString(j))) return slug;
        }
        // Older catalogs omit modality metadata. Never pick an explicitly text-only model.
        if (fallback != null) return fallback;
        throw new Failure(Reason.UNSUPPORTED);
    }

    private Response execute(Request.Builder request) throws IOException {
        for (int attempt = 0; ; attempt++) {
            checkActive();
            String token = tokens.accessToken(attempt > 0);
            var call = http.newCall(request.header("Authorization", "Bearer " + token).build());
            active = call;
            checkActive();
            var response = call.execute();
            if (response.isSuccessful()) return response;
            try (response) {
                if (response.code() == 401 && attempt == 0) continue;
                JSONObject message = null;
                try { message = new JSONObject(response.peekBody(65536).string()); }
                catch (JSONException ignored) {}
                throw failure(response, message);
            }
        }
    }

    private static Failure failure(Response response, JSONObject message) {
        var error = message == null ? null : message.optJSONObject("error");
        if (error == null) error = message;
        Reason reason = switch (error == null ? "" : error.optString("code")) {
            case "subscription_sharing_usage_limit_exceeded", "rate_limit_exceeded" -> Reason.LIMIT;
            case "subscription_sharing_user_not_eligible", "chatpass_v2_scope_not_authorized",
                    "chatpass_v2_invalid_authorization_context" -> Reason.RESTRICTED;
            case "subscription_sharing_invalid_user", "invalid_token" -> Reason.SIGN_IN;
            case "subscription_sharing_unsupported_capability", "subscription_sharing_route_not_supported",
                    "model_not_found" -> Reason.UNSUPPORTED;
            default -> switch (response.code()) {
                case 400, 404 -> Reason.UNSUPPORTED;
                case 401 -> Reason.SIGN_IN;
                case 403 -> Reason.RESTRICTED;
                case 429 -> Reason.LIMIT;
                default -> Reason.UNAVAILABLE;
            };
        };
        return new Failure(reason, response, error);
    }

    // Deltas and output_item.done can still be followed by a failed or incomplete turn.
    private JSONArray completedOutput(Response response) throws IOException, JSONException {
        var source = response.body().source();
        var data = new StringBuilder();
        while (!source.exhausted()) {
            checkActive();
            var line = source.readUtf8LineStrict(MAX_EVENT);
            if (line.startsWith("data:")) {
                if (data.length() + line.length() > MAX_EVENT) throw new Failure(Reason.INVALID_REPLY);
                data.append(line.substring(5)).append('\n');
            }
            if (!line.isEmpty() || data.length() == 0) continue;
            var event = new JSONObject(data.toString());
            data.setLength(0);
            switch (event.getString("type")) {
                case "response.completed" -> {
                    var result = event.getJSONObject("response");
                    if (!"completed".equals(result.getString("status")) || !result.isNull("error"))
                        throw new Failure(Reason.INVALID_REPLY);
                    return result.getJSONArray("output");
                }
                case "response.failed", "response.incomplete" -> throw failure(response, event.optJSONObject("response"));
                case "error" -> throw failure(response, event);
            }
        }
        throw new Failure(Reason.INVALID_REPLY);
    }

    private static Reply reply(JSONArray output, JSONArray input, String tool) throws JSONException, Failure {
        String callId = null, arguments = null;
        var text = new StringBuilder();
        boolean refused = false;
        for (int i = 0; i < output.length(); i++) {
            var item = output.getJSONObject(i);
            if (!item.isNull("status") && !"completed".equals(item.optString("status")))
                throw new Failure(Reason.INVALID_REPLY);
            switch (item.getString("type")) {
                case "function_call" -> {
                    if (callId != null || tool == null || !tool.equals(item.getString("name"))
                            || !"remote".equals(item.getString("namespace"))
                            || !(item.get("call_id") instanceof String id) || id.isBlank()
                            || !(item.get("arguments") instanceof String args) || args.isBlank())
                        throw new Failure(Reason.INVALID_REPLY);
                    for (int j = 0; j < input.length(); j++)
                        if (id.equals(input.getJSONObject(j).optString("call_id"))) throw new Failure(Reason.INVALID_REPLY);
                    callId = id;
                    arguments = args;
                }
                case "message" -> {
                    var parts = item.getJSONArray("content");
                    for (int j = 0; j < parts.length(); j++) {
                        var part = parts.getJSONObject(j);
                        if (text.length() > 0) text.append('\n');
                        if ("refusal".equals(part.getString("type"))) {
                            refused = true;
                            text.append(part.getString("refusal"));
                        } else if ("output_text".equals(part.getString("type"))) text.append(part.getString("text"));
                        else throw new Failure(Reason.INVALID_REPLY);
                    }
                }
                case "reasoning", "reasoning_deadline", "current_time_reminder", "clock_call", "clock_call_output" -> {}
                default -> throw new Failure(Reason.INVALID_REPLY);
            }
        }
        if (callId == null ? text.toString().isBlank() : refused) throw new Failure(Reason.INVALID_REPLY);
        // HTTP store=false needs the complete prior output, including encrypted reasoning and message phases.
        for (int i = 0; i < output.length(); i++) input.put(output.getJSONObject(i));
        return new Reply(text.toString(), callId, arguments);
    }
}
