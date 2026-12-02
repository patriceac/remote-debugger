package com.patrice.remotedebugger;

import android.app.AlertDialog;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.SharedPreferences;
import android.net.Uri;
import android.provider.OpenableColumns;
import android.text.InputType;
import android.text.format.Formatter;
import android.view.ViewGroup;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.TextView;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;

import static com.patrice.remotedebugger.MobileUi.*;

final class SupportWorkspace {
    private final MainActivity app;
    private final MobileUi ui;
    private final SharedPreferences preferences;
    private String folder = "";
    private List<Entry> entries;
    private boolean loading;
    private int listing;
    private SupportClient.Task transfer;

    record Entry(String name, String path, boolean directory, long size) {}
    interface Transfer<T> { T run(SupportClient.Task task, MobileFiles.Progress progress) throws Exception; }

    SupportWorkspace(MainActivity app, MobileUi ui, SharedPreferences preferences) {
        this.app = app;
        this.ui = ui;
        this.preferences = preferences;
    }

    void reset() {
        if (transfer != null) cancelTransfer(transfer);
        listing++;
        folder = "";
        entries = null;
        loading = false;
    }

    void shutdown() {
        if (transfer != null) cancelTransfer(transfer);
    }

    void files(ViewGroup parent) {
        var layout = ui.content(parent);
        ui.title(layout, app.getString(R.string.files), ui.refreshButton(false, () -> load(folder)));
        if (app.currentSession() == null) {
            layout.addView(ui.text(app.getString(R.string.connect_to_browse_files), 16, MUTED, false));
            return;
        }
        String path = folder.isEmpty() ? app.workspacePath() : folder;
        if (!path.isEmpty()) layout.addView(ui.text(path, 14, MUTED, false));
        ui.space(layout, 12);
        var actions = ui.row();
        actions.addView(ui.button(app.getString(R.string.go_to_folder), this::chooseFolder), new LinearLayout.LayoutParams(0, WRAP, 1));
        var uploadSpec = new LinearLayout.LayoutParams(0, WRAP, 1); uploadSpec.leftMargin = ui.dp(8);
        actions.addView(ui.button(app.getString(R.string.upload), this::chooseUpload), uploadSpec);
        layout.addView(actions);
        ui.space(layout, 16);
        if (!path.isEmpty() && !MobileFiles.parent(path).isEmpty()) ui.item(layout, "Files", app.getString(R.string.parent_folder), null, () -> load(MobileFiles.parent(path)));
        if (entries == null) {
            layout.addView(ui.text(app.getString(R.string.loading_files), 16, MUTED, false));
            if (!loading) load(folder);
            return;
        }
        if (entries.isEmpty()) layout.addView(ui.text(app.getString(R.string.empty_folder), 16, MUTED, false));
        for (Entry file : entries)
            ui.item(layout, file.directory() ? "Files" : "Document", file.name(),
                    file.directory() ? null : Formatter.formatFileSize(app, file.size()), () -> {
                        if (file.directory()) load(file.path());
                        else fileMenu(file);
                    });
    }

    private void load(String path) {
        var session = app.currentSession();
        if (session == null) { app.toast(app.getString(R.string.connect_to_windows_first)); return; }
        int revision = ++listing;
        loading = true;
        app.async(() -> {
            Object response = session.call("files", Wire.json("path", path));
            if (!(response instanceof JSONArray array)) throw new IOException(app.getString(R.string.invalid_file_listing));
            var files = new ArrayList<Entry>();
            for (int i = 0; i < array.length(); i++) {
                var item = array.getJSONObject(i);
                files.add(new Entry(item.getString("name"), item.getString("path"), item.optBoolean("directory"), item.optLong("size")));
            }
            files.sort(Comparator.comparing(Entry::directory).reversed().thenComparing(Entry::name, String.CASE_INSENSITIVE_ORDER));
            return files;
        }, result -> {
            if (listing != revision || session != app.currentSession()) return;
            folder = path;
            entries = result;
            loading = false;
            if (app.showingFiles()) app.render();
        }, error -> {
            if (listing != revision || session != app.currentSession()) return;
            loading = false;
            if (app.showingFiles()) app.showError(app.getString(R.string.could_not_open_folder), error);
        });
    }

    private void chooseFolder() {
        EditText path = app.field(app.getString(R.string.windows_folder_path), InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD);
        path.setText(folder.isEmpty() ? app.workspacePath() : folder);
        app.form(app.getString(R.string.go_to_folder), path, R.string.open, () -> load(MainActivity.value(path)));
    }

    private void fileMenu(Entry file) {
        new AlertDialog.Builder(app).setTitle(file.name()).setItems(ui.strings(R.string.download, R.string.file_details), (d, n) -> {
            if (n == 0) download(file);
            else app.rpc("file.info", Wire.json("path", file.path()), result -> details(file.name(), result));
        }).show();
    }

    private void chooseUpload() {
        var session = app.currentSession();
        String directory = folder;
        if (session == null) return;
        app.chooseUpload(source -> {
            if (app.currentSession() != session) return;
            String name = fileName(source);
            if (name == null) { app.toast(app.getString(R.string.file_provider_no_name)); return; }
            String path;
            try { path = MobileFiles.target(directory, name); }
            catch (IllegalArgumentException error) { app.showError(app.getString(R.string.upload_failed), error); return; }
            boolean exists = folder.equals(directory) && entries != null &&
                    entries.stream().anyMatch(x -> !x.directory() && x.name().equalsIgnoreCase(name));
            if (exists) {
                new AlertDialog.Builder(app).setTitle(app.getString(R.string.replace_file_title, name))
                        .setMessage(app.getString(R.string.replace_file_prompt, app.pcName()))
                        .setNegativeButton(R.string.cancel, null).setPositiveButton(R.string.replace, (d, n) -> upload(session, source, name, path, true)).show();
            } else upload(session, source, name, path, false);
        });
    }

    private void upload(SupportClient.Session session, Uri source, String name, String target, boolean overwrite) {
        runTransfer(app.getString(R.string.uploading_file, name), (task, progress) -> {
            try (var stream = app.getContentResolver().openInputStream(source)) {
                if (stream == null) throw new IOException(app.getString(R.string.cannot_open_file));
                MobileFiles.upload(app.getCacheDir(), session, stream, target, overwrite, task, progress);
                return null;
            }
        }, result -> { app.toast(app.getString(R.string.upload_verified)); if (app.showingFiles()) load(folder); });
    }

    private void download(Entry file) {
        var session = app.currentSession();
        if (session == null) return;
        runTransfer(app.getString(R.string.downloading_file, file.name()), (task, progress) -> MobileFiles.download(app.getCacheDir(), session, file.path(), task, progress), result ->
                app.saveAs(file.name(), "application/octet-stream", target -> {
                    try (var incoming = new java.io.FileInputStream(result.data());
                         var outgoing = app.getContentResolver().openOutputStream(target)) {
                        if (outgoing == null) throw new IOException(app.getString(R.string.cannot_open_location));
                        incoming.transferTo(outgoing);
                    }
                    result.remove();
                }));
    }

    private String fileName(Uri source) {
        try (var cursor = app.getContentResolver().query(source, new String[]{OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            return cursor != null && cursor.moveToFirst() ? cursor.getString(0) : null;
        }
    }

    private <T> void runTransfer(String title, Transfer<T> work, java.util.function.Consumer<T> done) {
        if (transfer != null) { app.toast(app.getString(R.string.transfer_already_in_progress)); return; }
        var task = new SupportClient.Task();
        transfer = task;
        var pane = ui.column();
        pane.setPadding(ui.dp(24), ui.dp(12), ui.dp(24), ui.dp(8));
        var bar = new ProgressBar(app, null, android.R.attr.progressBarStyleHorizontal);
        bar.setIndeterminate(true);
        bar.setMax(100);
        pane.addView(bar);
        var label = ui.text(app.getString(R.string.preparing), 15, MUTED, false);
        pane.addView(label);
        var dialog = new AlertDialog.Builder(app).setTitle(title).setView(pane).setCancelable(false)
                .setNegativeButton(R.string.cancel, (d, n) -> cancelTransfer(task)).show();
        var lastUpdate = new AtomicLong();
        app.async(() -> work.run(task, (bytes, total) -> {
            long now = System.nanoTime();
            if (bytes != total && now - lastUpdate.get() < TimeUnit.MILLISECONDS.toNanos(180)) return;
            lastUpdate.set(now);
            app.runOnUiThread(() -> {
                if (transfer != task) return;
                bar.setIndeterminate(false);
                bar.setProgress(total <= 0 ? 100 : (int)(100 * bytes / total));
                label.setText(Formatter.formatFileSize(app, bytes) + " / " + Formatter.formatFileSize(app, total));
            });
        }), result -> {
            if (transfer == task) transfer = null;
            dialog.dismiss();
            if (!task.cancelled) done.accept(result);
        }, error -> {
            if (transfer == task) transfer = null;
            dialog.dismiss();
            if (!task.cancelled) app.showError(title, error);
        });
    }

    private void cancelTransfer(SupportClient.Task task) {
        task.cancelled = true;
        app.async(() -> { task.close(); return null; }, ignored -> {});
    }

    void tools(ViewGroup parent) {
        var layout = ui.content(parent);
        ui.title(layout, app.getString(R.string.tools), null);
        ui.space(layout, 11);
        ui.item(layout, "System", app.getString(R.string.system), null, this::system);
        ui.item(layout, "Processes", app.getString(R.string.processes), null, this::processes);
        ui.item(layout, "Network", app.getString(R.string.network), null, () -> query(app.getString(R.string.network), "network", Wire.json()));
        ui.item(layout, "Services", app.getString(R.string.services), null, () -> query(app.getString(R.string.services), "services", Wire.json()));
        ui.item(layout, "Event logs", app.getString(R.string.event_logs), null, this::eventLogs);
        ui.item(layout, "Wake on LAN", app.getString(R.string.wake_on_lan), null, this::wake);
        ui.space(layout, 24);
        layout.addView(ui.button(app.getString(R.string.end_support), app::endSupport), new LinearLayout.LayoutParams(FILL, WRAP));
    }

    private void system() {
        String[] options = ui.strings(R.string.system_overview, R.string.connection_details, R.string.support_history);
        new AlertDialog.Builder(app).setTitle(R.string.system).setItems(options, (d, n) -> {
            if (n == 0) query(options[n], "system", Wire.json());
            if (n == 1) app.rpc("status", Wire.json(), info -> {
                var session = app.currentSession();
                if (session != null) details(options[n], Wire.json("route", session.activeRoute,
                        "fingerprint", session.peer().fingerprint(), "computer", info));
            });
            if (n == 2) query(options[n], "history", Wire.json());
        }).show();
    }

    private void processes() {
        app.rpc("processes", Wire.json(), result -> {
            JSONArray list = result instanceof JSONArray array ? array : result instanceof JSONObject data ? data.optJSONArray("processes") : null;
            if (list == null || list.length() == 0) { details(app.getString(R.string.processes), result); return; }
            var labels = new ArrayList<String>();
            var pids = new ArrayList<Integer>();
            for (int i = 0; i < list.length(); i++) {
                JSONObject entry = list.optJSONObject(i);
                if (entry == null || entry.optInt("pid") <= 0) continue;
                pids.add(entry.optInt("pid"));
                labels.add(entry.optString("name", app.getString(R.string.process)) + " · " + entry.optInt("pid"));
            }
            new AlertDialog.Builder(app).setTitle(R.string.processes).setItems(labels.toArray(String[]::new),
                            (dialog, index) -> query(labels.get(index), "process.info", Wire.json("pid", pids.get(index))))
                    .setPositiveButton(R.string.done, null).show();
        });
    }

    private void eventLogs() {
        new AlertDialog.Builder(app).setTitle(R.string.event_logs).setItems(ui.strings(R.string.application, R.string.system),
                (d, n) -> query(app.getString(n == 0 ? R.string.application_events : R.string.system_events), "events",
                        Wire.json("log", n == 0 ? "Application" : "System", "count", 30))).show();
    }

    private void query(String title, String operation, JSONObject args) {
        app.rpc(operation, args, reply -> details(title, reply));
    }

    private void details(String title, Object value) {
        String report = format(value);
        var scroll = new ScrollView(app);
        scroll.setPadding(ui.dp(20), ui.dp(10), ui.dp(20), 0);
        TextView content = ui.text(report, 15, TEXT, false);
        content.setTextIsSelectable(true);
        content.setLineSpacing(ui.dp(3), 1f);
        scroll.addView(content);
        new AlertDialog.Builder(app).setTitle(title).setView(scroll).setPositiveButton(R.string.done, null)
                .setNeutralButton(R.string.copy, (d, n) -> app.getSystemService(ClipboardManager.class).setPrimaryClip(ClipData.newPlainText(title, report))).show();
    }

    private static String format(Object value) {
        try {
            if (value instanceof JSONArray array) return array.toString(2);
            if (value instanceof JSONObject obj) {
                String stdout = obj.optString("stdout", "");
                if (!stdout.isBlank()) return stdout;
                return obj.toString(2);
            }
        } catch (org.json.JSONException ignored) {}
        return String.valueOf(value);
    }

    private void wake() {
        if (app.currentClient() == null) { app.toast(app.getString(R.string.set_up_access_first)); return; }
        var actions = app.currentSession() == null ? ui.strings(R.string.send_from_phone) :
                ui.strings(R.string.send_from_phone, R.string.send_through_windows, R.string.windows_network_adapters);
        new AlertDialog.Builder(app).setTitle(R.string.wake_on_lan).setItems(actions, (d, n) -> {
            if (n == 2) query(app.getString(R.string.network_adapters), "wake.info", Wire.json());
            else wakeForm(n == 1, null);
        }).show();
    }

    void wakeForm(boolean throughPc, PhoneComputers.Wake saved) {
        var fields = ui.column();
        var mac = app.field(app.getString(R.string.mac_address), InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD);
        var address = app.field(app.getString(R.string.destination_address_hint), InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        var port = app.field(app.getString(R.string.udp_port), InputType.TYPE_CLASS_NUMBER);
        mac.setText(saved == null ? preferences.getString("wake-mac", "") : saved.macAddress());
        address.setText(saved == null ? preferences.getString("wake-destination", "") : saved.destination());
        port.setText(saved == null ? preferences.getString("wake-port", "9") : Integer.toString(saved.port()));
        fields.addView(mac); fields.addView(address); fields.addView(port);
        app.form(app.getString(R.string.wake_on_lan), fields, R.string.send, () -> {
            String device = MainActivity.value(mac), destination = MainActivity.value(address);
            int udp;
            try { udp = Integer.parseInt(MainActivity.value(port)); }
            catch (NumberFormatException error) { throw new UiError.Input(R.string.invalid_udp_port); }
            if (udp < 1 || udp > 65535) throw new UiError.Input(R.string.invalid_udp_port);
            Runnable sent = () -> {
                preferences.edit().putString("wake-mac", device).putString("wake-destination", destination)
                        .putString("wake-port", Integer.toString(udp)).apply();
                app.toast(app.getString(R.string.wake_packet_sent));
            };
            if (throughPc) app.rpc("wake", Wire.json("macAddress", device, "destination", destination, "port", udp), reply -> sent.run());
            else {
                var client = app.currentClient();
                if (client != null) app.async(() -> { client.wake(device, destination, udp); return null; }, ignored -> sent.run());
            }
        });
    }
}
