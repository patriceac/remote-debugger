package com.patrice.remotedebugger;

import android.app.AlertDialog;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.SharedPreferences;
import android.net.Uri;
import android.provider.OpenableColumns;
import android.text.InputType;
import android.text.format.Formatter;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.CheckBox;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.TextView;

import com.patrice.remotedebugger.MobileFiles.Entry;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.IOException;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;

import static com.patrice.remotedebugger.MobileUi.*;

final class SupportWorkspace {
    private final MainActivity app;
    private final MobileUi ui;
    private final SharedPreferences preferences;
    private final ArrayDeque<String> history = new ArrayDeque<>();
    private final LinkedHashSet<Entry> selected = new LinkedHashSet<>();
    private String folder = "";
    private List<Entry> entries;
    private Exception listingError;
    private boolean loading, selecting;
    private int listing;
    private SupportClient.Task transfer;

    interface Transfer<T> { T run(SupportClient.Task task, MobileFiles.Progress progress) throws Exception; }

    SupportWorkspace(MainActivity app, MobileUi ui, SharedPreferences preferences) {
        this.app = app;
        this.ui = ui;
        this.preferences = preferences;
    }

    void reset() {
        if (transfer != null) cancelTransfer(transfer);
        listing++;
        history.clear();
        selected.clear();
        selecting = false;
        folder = "";
        listingError = null;
        entries = null;
        loading = false;
    }

    void shutdown() {
        if (transfer != null) cancelTransfer(transfer);
    }

    boolean back() {
        if (selecting) { selectFiles(false); return true; }
        if (history.isEmpty()) return false;
        reload(history.pop());
        return true;
    }

    void files(ViewGroup parent) {
        var layout = ui.content(parent);
        layout.setPadding(ui.dp(20), ui.dp(8), ui.dp(16), ui.dp(20));
        ui.title(layout, app.getString(R.string.files), ui.refreshButton(false, () -> load(folder)));
        String path = folder.isEmpty() ? app.workspacePath() : folder;
        if (!path.isEmpty()) layout.addView(ui.text(path, 17, MUTED, false));
        ui.space(layout, 21);
        var actions = ui.row();
        TextView download = null;
        if (selecting) {
            fileButton(actions, "Back", R.string.cancel, 1, () -> selectFiles(false));
            download = fileButton(actions, "Receive", R.string.download, 1.5f, this::downloadSelection);
            updateDownload(download);
        } else {
            fileButton(actions, "Files", R.string.go_to_folder, 1.2f, this::chooseFolder);
            fileButton(actions, "Upload", R.string.upload, 1, this::uploadMenu);
            fileButton(actions, "Select", R.string.files_select, 1, () -> selectFiles(true));
            enable(actions.getChildAt(1), entries != null);
            enable(actions.getChildAt(2), entries != null && !entries.isEmpty());
        }
        layout.addView(actions);
        ui.space(layout, 20);
        ui.divider(layout);
        if (listingError != null) {
            ui.space(layout, 16);
            layout.addView(ui.text(app.getString(R.string.could_not_open_folder), 17, TEXT, true));
            ui.space(layout, 5);
            layout.addView(ui.text(UiError.message(app, listingError, R.string.operation_failed), 15, MUTED, false));
            layout.addView(ui.link(R.string.files_retry, BLUE, () -> reload(folder)));
            return;
        }
        if (entries == null) {
            ui.space(layout, 16);
            layout.addView(ui.text(app.getString(R.string.loading_files), 16, MUTED, false));
            if (!loading) reload(folder);
            return;
        }
        String up = MobileFiles.parent(path);
        if (!selecting && !up.isEmpty())
            fileRow(layout, new Entry("..", up, true, 0), null).setContentDescription(app.getString(R.string.parent_folder));
        if (entries.isEmpty()) layout.addView(ui.text(app.getString(R.string.empty_folder), 16, MUTED, false));
        for (Entry file : entries) fileRow(layout, file, download);
    }

    private TextView fileButton(LinearLayout actions, String icon, int label, float weight, Runnable click) {
        var button = ui.row();
        button.setGravity(Gravity.CENTER);
        button.setMinimumHeight(ui.dp(44));
        button.setPadding(ui.dp(4), 0, ui.dp(4), 0);
        button.setBackground(ui.shape(BACK, 0xff858e99, 6));
        boolean narrow = app.getResources().getConfiguration().screenWidthDp < 390;
        int size = ui.dp(narrow ? 19 : 23);
        button.addView(ui.icon(icon, TEXT), new LinearLayout.LayoutParams(size, size));
        var text = ui.text(app.getString(label), 14, TEXT, false);
        text.setGravity(Gravity.CENTER);
        text.setMaxLines(1);
        text.setAutoSizeTextTypeUniformWithConfiguration(11, 14, 1, TypedValue.COMPLEX_UNIT_SP);
        var caption = new LinearLayout.LayoutParams(WRAP, WRAP);
        caption.leftMargin = ui.dp(narrow ? 5 : 10);
        button.addView(text, caption);
        ui.action(button, click);
        var spec = new LinearLayout.LayoutParams(0, WRAP, weight);
        if (actions.getChildCount() != 0) spec.leftMargin = ui.dp(10);
        actions.addView(button, spec);
        return text;
    }

    private View fileRow(LinearLayout layout, Entry file, TextView download) {
        var row = ui.row();
        row.setMinimumHeight(ui.dp(file.directory() ? 57 : 70));
        row.setPadding(ui.dp(7), ui.dp(6), ui.dp(2), ui.dp(6));
        row.addView(ui.icon(file.directory() ? "Files" : "Document", TEXT), new LinearLayout.LayoutParams(ui.dp(29), ui.dp(29)));
        var labels = ui.column();
        labels.addView(ui.text(file.name(), 18, TEXT, false));
        if (!file.directory()) {
            ui.space(labels, 4);
            labels.addView(ui.text(Formatter.formatShortFileSize(app, file.size()), 16, MUTED, false));
        }
        var spec = new LinearLayout.LayoutParams(0, WRAP, 1);
        spec.setMargins(ui.dp(20), 0, ui.dp(8), 0);
        row.addView(labels, spec);
        if (download != null) {
            var check = new CheckBox(app);
            check.setContentDescription(file.name());
            check.setChecked(selected.contains(file));
            check.setOnCheckedChangeListener((v, checked) -> {
                if (checked) selected.add(file); else selected.remove(file);
                updateDownload(download);
            });
            row.addView(check);
            ui.action(row, check::toggle);
        } else {
            row.addView(ui.icon("Next", TEXT), new LinearLayout.LayoutParams(ui.dp(20), ui.dp(20)));
            ui.action(row, () -> { if (file.directory()) load(file.path()); else fileMenu(file); });
        }
        layout.addView(row);
        ui.divider(layout);
        return row;
    }

    private void selectFiles(boolean active) {
        selected.clear();
        selecting = active;
        if (app.showingFiles()) app.render();
    }

    private static void enable(View button, boolean enabled) {
        button.setEnabled(enabled);
        button.setAlpha(enabled ? 1f : .45f);
    }

    private void updateDownload(TextView caption) {
        caption.setText(app.getString(R.string.files_download_count, selected.size()));
        enable((View) caption.getParent(), !selected.isEmpty());
    }

    private void load(String path) {
        String destination = path.equalsIgnoreCase(app.workspacePath()) ? "" : path;
        if (!destination.equalsIgnoreCase(folder)) {
            if (destination.equalsIgnoreCase(history.peek())) history.pop();
            else history.push(folder);
        }
        reload(destination);
    }

    private void reload(String path) {
        var session = app.currentSession();
        boolean repaint = loading || entries != null || listingError != null;
        int revision = ++listing;
        folder = path;
        selected.clear();
        selecting = false;
        entries = null;
        listingError = session == null ? new UiError.Io(R.string.connect_to_windows_first) : null;
        loading = session != null;
        if ((repaint || session == null) && app.showingFiles()) app.render();
        if (session == null) return;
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
            if (listing != revision) return;
            loading = false;
            if (session != app.currentSession()) return;
            entries = result;
            if (app.showingFiles()) app.render();
        }, error -> {
            if (listing != revision) return;
            loading = false;
            if (session != app.currentSession()) return;
            listingError = error;
            if (app.showingFiles()) app.render();
        });
    }

    private void chooseFolder() {
        EditText path = app.field(app.getString(R.string.windows_folder_path), InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD);
        path.setText(folder.isEmpty() ? app.workspacePath() : folder);
        app.form(app.getString(R.string.go_to_folder), path, R.string.open, () -> load(MainActivity.value(path).replace('/', '\\')));
    }

    private void fileMenu(Entry file) {
        var menu = ui.sheet(file.name());
        menu.add("Receive", R.string.download, () -> download(file));
        menu.add("Document", R.string.file_details,
                () -> app.rpc("file.info", Wire.json("path", file.path()), result -> details(file.name(), result)));
        menu.show();
    }

    private void uploadMenu() {
        var menu = ui.sheet(app.getString(R.string.upload));
        menu.add("Document", R.string.upload_file, this::chooseUpload);
        menu.add("Files", R.string.upload_folder, () -> {
            var session = app.currentSession();
            if (session == null) return;
            String directory = folder.isEmpty() ? app.workspacePath() : folder;
            app.chooseTree(tree -> {
                if (app.currentSession() != session) return;
                runTransfer(app.getString(R.string.upload_folder), (task, progress) -> {
                    new FolderTransfer(app, session, task, progress).upload(tree, directory);
                    return null;
                }, result -> { app.toast(app.getString(R.string.upload_verified)); if (app.showingFiles()) load(folder); });
            });
        });
        menu.show();
    }

    private void downloadSelection() {
        var session = app.currentSession();
        if (session == null || selected.isEmpty()) return;
        var files = List.copyOf(selected);
        if (files.size() == 1 && !files.get(0).directory()) {
            selectFiles(false);
            download(files.get(0));
            return;
        }
        app.chooseTree(tree -> {
            if (app.currentSession() != session) return;
            runTransfer(app.getString(R.string.files_download_count, files.size()), (task, progress) -> {
                new FolderTransfer(app, session, task, progress).download(files, tree);
                return null;
            }, result -> { selectFiles(false); app.toast(app.getString(R.string.saved)); });
        });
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
                    result.save(app.getContentResolver(), target, null);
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
        ui.item(layout, "System", app.getString(R.string.system_overview), null, () -> query(app.getString(R.string.system_overview), "system", Wire.json()));
        ui.item(layout, "Processes", app.getString(R.string.processes), null, this::processes);
        ui.item(layout, "Network", app.getString(R.string.network), null, () -> query(app.getString(R.string.network), "network", Wire.json()));
        ui.item(layout, "Services", app.getString(R.string.services), null, () -> query(app.getString(R.string.services), "services", Wire.json()));
        ui.item(layout, "Event logs", app.getString(R.string.event_logs), null, this::eventLogs);
        ui.item(layout, "Wake on LAN", app.getString(R.string.wake_on_lan), null, this::wake);
        ui.space(layout, 20);
        ui.item(layout, "Devices", app.getString(R.string.connection_details), null, () -> app.rpc("status", Wire.json(), info -> {
            var session = app.currentSession();
            if (session != null) details(app.getString(R.string.connection_details), Wire.json("route", session.controlRoute(),
                    "fingerprint", session.peer().fingerprint(), "computer", info));
        }));
        ui.item(layout, "Event logs", app.getString(R.string.support_history), null, () -> query(app.getString(R.string.support_history), "history", Wire.json()));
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
                labels.add(DiagnosticReport.process(app, entry));
            }
            new AlertDialog.Builder(app).setTitle(R.string.processes).setItems(labels.toArray(String[]::new),
                            (dialog, index) -> query(app.getString(R.string.process) + " " + pids.get(index), "process.info", Wire.json("pid", pids.get(index))))
                    .setNeutralButton(R.string.diagnostic_raw, (d, n) -> details(app.getString(R.string.processes), result, true))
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
        details(title, value, false);
    }

    private void details(String title, Object value, boolean expanded) {
        var scroll = new ScrollView(app);
        scroll.setPadding(ui.dp(20), ui.dp(10), ui.dp(20), 0);
        var content = ui.column();
        var summary = ui.text(DiagnosticReport.summary(app, value), 16, TEXT, false);
        summary.setTextIsSelectable(true);
        summary.setLineSpacing(ui.dp(4), 1f);
        content.addView(summary);
        var raw = ui.text("", 13, MUTED, false);
        raw.setTypeface(android.graphics.Typeface.MONOSPACE);
        raw.setTextIsSelectable(true);
        var toggle = ui.link(R.string.diagnostic_raw, BLUE, () -> {});
        raw.setVisibility(View.GONE);
        toggle.setOnClickListener(v -> {
            if (raw.length() == 0) raw.setText(DiagnosticReport.raw(value));
            boolean show = raw.getVisibility() == View.GONE;
            raw.setVisibility(show ? View.VISIBLE : View.GONE);
            toggle.setText(show ? R.string.diagnostic_hide_raw : R.string.diagnostic_raw);
        });
        if (expanded) toggle.performClick();
        content.addView(toggle);
        content.addView(raw);
        scroll.addView(content);
        new AlertDialog.Builder(app).setTitle(title).setView(scroll).setPositiveButton(R.string.done, null)
                .setNeutralButton(R.string.copy, (d, n) -> app.getSystemService(ClipboardManager.class)
                        .setPrimaryClip(ClipData.newPlainText(title, raw.getVisibility() == View.VISIBLE ? raw.getText() : summary.getText()))).show();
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
