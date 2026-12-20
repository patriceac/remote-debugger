package com.patrice.remotedebugger;

import android.content.Context;
import android.text.format.Formatter;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.time.Instant;
import java.time.ZoneId;
import java.time.format.DateTimeFormatter;
import java.time.format.FormatStyle;
import java.util.StringJoiner;

final class DiagnosticReport {
    static String raw(Object value) {
        try {
            if (value instanceof JSONObject obj) return obj.toString(2);
            if (value instanceof JSONArray array) return array.toString(2);
        } catch (JSONException ignored) {}
        return value instanceof String text ? JSONObject.quote(text) : String.valueOf(value);
    }

    static String summary(Context app, Object value) {
        // Windows sends network, service and event data as JSON inside PowerShell stdout.
        if (value instanceof JSONObject reply && reply.has("stdout")) {
            String output = text(reply, "stdout").trim(), error = text(reply, "stderr").trim();
            if (reply.optInt("exitCode") != 0 || output.isEmpty() && !error.isEmpty())
                return error.isEmpty() ? app.getString(R.string.operation_failed) : excerpt(error);
            try {
                if (output.startsWith("[")) value = new JSONArray(output);
                else if (output.startsWith("{")) value = new JSONObject(output);
                else return output.isEmpty() ? app.getString(R.string.diagnostic_empty) : excerpt(output);
            } catch (JSONException invalid) { return app.getString(R.string.diagnostic_incomplete); }
        }
        if (value instanceof JSONArray array) return rows(app, array);
        if (!(value instanceof JSONObject data)) return app.getString(R.string.diagnostic_empty);
        for (String key : new String[]{"processes", "wakeAdapters", "Adapters"}) {
            if (data.optJSONArray(key) != null) return rows(app, data.optJSONArray(key));
        }
        if (data.opt("computer") instanceof JSONObject pc) {
            String route = text(data, "route");
            return join(text(pc, "machine"), text(pc, "user")) + "\n" + text(pc, "os") + "\n" +
                    join("Remote Debugger " + text(pc, "version"), route) + "\n" + text(pc, "workspace");
        }
        if (data.has("machine")) {
            var lines = new StringJoiner("\n").add(text(data, "machine")).add(text(data, "os"));
            String load = join(percent("CPU", data, "cpuPercentTotalMachine"), percent("GPU", data, "gpuPercent"));
            if (!load.isEmpty()) lines.add(load);
            long total = data.optLong("physicalMemoryTotalBytes", -1), free = data.optLong("physicalMemoryAvailableBytes", -1);
            if (total >= free && free >= 0) lines.add(app.getString(R.string.diagnostic_memory, size(app, total - free), size(app, total)));
            JSONArray volumes = data.optJSONArray("volumes");
            for (int i = 0; volumes != null && i < volumes.length(); i++) {
                JSONObject disk = volumes.optJSONObject(i);
                if (disk != null && disk.optBoolean("ready")) lines.add(app.getString(R.string.diagnostic_drive,
                        text(disk, "name"), size(app, disk.optLong("freeBytes")), size(app, disk.optLong("totalBytes"))));
            }
            return lines.toString();
        }
        if (data.has("path")) return text(data, "path") + "\n" + join(size(app, data.optLong("size")), text(data, "fileVersion"));
        if (data.has("pid")) {
            String result = process(app, data);
            if (data.has("threads")) result += "\n" + app.getString(R.string.diagnostic_threads, data.optInt("threads"));
            if (data.optJSONObject("binary") != null) result += "\n" + summary(app, data.optJSONObject("binary"));
            return result;
        }
        return row(app, data);
    }

    static String process(Context app, JSONObject data) {
        return join(data.optString("name", app.getString(R.string.process)), "PID " + data.optInt("pid"),
                percent("CPU", data, "cpuPercentTotalMachine"),
                data.isNull("workingSetBytes") ? "" : size(app, data.optLong("workingSetBytes")),
                data.optBoolean("responding", true) ? "" : app.getString(R.string.diagnostic_unresponsive));
    }

    private static String rows(Context app, JSONArray items) {
        JSONObject first = items.optJSONObject(0);
        if (first == null) return app.getString(R.string.diagnostic_empty);
        boolean history = first.has("operation");
        var lines = new StringJoiner(first.has("ProviderName") ? "\n\n" : "\n");
        if (first.has("Status")) {
            int running = 0;
            for (int i = 0; i < items.length(); i++) {
                var service = items.optJSONObject(i);
                if (service != null && service.optInt("Status") == 4) running++;
            }
            lines.add(app.getString(R.string.diagnostic_services, running, items.length()));
        }
        int shown = Math.min(12, items.length());
        for (int i = 0; i < shown; i++) {
            JSONObject item = items.optJSONObject(history ? items.length() - 1 - i : i);
            if (item != null) lines.add(row(app, item));
        }
        if (shown < items.length()) lines.add(app.getString(R.string.diagnostic_more, items.length() - shown));
        return lines.toString();
    }

    private static String row(Context app, JSONObject item) {
        if (item.has("pid")) return process(app, item);
        if (item.has("Status")) {
            int status = item.optInt("Status", -1);
            String[] labels = app.getResources().getStringArray(R.array.diagnostic_service_states);
            return join(item.optString("DisplayName", text(item, "Name")), status > 0 && status < labels.length ? labels[status] : text(item, "Status"));
        }
        if (item.has("ProviderName")) return join(time(app, text(item, "TimeCreated")), text(item, "LevelDisplayName"),
                text(item, "ProviderName"), text(item, "Id")) + "\n" + excerpt(text(item, "Message"));
        if (item.has("operation")) return join(time(app, text(item, "start")), text(item, "operation"),
                item.optBoolean("ok") ? "OK" : app.getString(R.string.operation_failed), text(item, "error"));
        if (item.has("macAddress")) return join(text(item, "name"), text(item, "address"), text(item, "macAddress"));
        if (item.has("InterfaceAlias")) {
            var addresses = new StringJoiner(", ");
            JSONArray v4 = item.optJSONArray("IPv4Address");
            for (int i = 0; v4 != null && i < v4.length(); i++)
                if (v4.optJSONObject(i) != null) addresses.add(text(v4.optJSONObject(i), "IPAddress"));
            return join(text(item, "InterfaceAlias"), addresses.toString());
        }
        return app.getString(R.string.diagnostic_incomplete);
    }

    private static String text(JSONObject obj, String key) { return obj.isNull(key) ? "" : obj.optString(key); }
    private static String size(Context app, long bytes) { return Formatter.formatShortFileSize(app, bytes); }
    private static String percent(String name, JSONObject obj, String key) {
        return obj.isNull(key) ? "" : name + " " + Math.round(obj.optDouble(key)) + "%";
    }
    private static String join(String... parts) {
        var result = new StringJoiner(" · ");
        for (String part : parts) if (!part.isBlank()) result.add(part);
        return result.toString();
    }
    private static String excerpt(String text) {
        return text.length() <= 180 ? text : text.substring(0, 180).trim() + "…";
    }
    private static String time(Context app, String text) {
        try {
            Instant at = text.startsWith("/Date(") ? Instant.ofEpochMilli(Long.parseLong(text.substring(6, text.indexOf(')')))) : Instant.parse(text);
            return DateTimeFormatter.ofLocalizedDateTime(FormatStyle.SHORT).withLocale(app.getResources().getConfiguration().getLocales().get(0))
                    .withZone(ZoneId.systemDefault()).format(at);
        } catch (RuntimeException invalid) { return text; }
    }
}
