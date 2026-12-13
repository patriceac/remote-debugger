package com.patrice.remotedebugger;

import android.Manifest;
import android.app.Activity;
import android.app.AlertDialog;
import android.app.Dialog;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Intent;
import android.content.SharedPreferences;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.PopupMenu;
import android.widget.TextView;
import android.widget.Toast;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.IOException;
import java.time.Instant;
import java.time.ZoneId;
import java.time.format.DateTimeFormatter;
import java.time.format.FormatStyle;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;
import java.util.function.Consumer;

import static com.patrice.remotedebugger.MobileUi.*;

public final class MainActivity extends Activity {
    private static final String[] TAB_ICONS = {"Devices", "Screen", "Files", "Tools"};
    private static final int[] TAB_LABELS = {R.string.devices, R.string.screen, R.string.files, R.string.tools};
    private static final String REMOVED_COMPUTERS = "removed-computers";
    private static final String SKIPPED_ACTIVATION_KEY = "skipped-controller-key";
    private static final long DEVICE_REFRESH_INTERVAL_MS = TimeUnit.MINUTES.toMillis(5);
    private static final int EXPORT_ACCESS = 1, IMPORT_ACCESS = 2, SAVE_OUTPUT = 3, PICK_UPLOAD = 4;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final ExecutorService io = Executors.newFixedThreadPool(4);
    private final ExecutorService screenIo = Executors.newSingleThreadExecutor();
    private final ThreadPoolExecutor inputIo = new ThreadPoolExecutor(1, 1, 0, TimeUnit.MILLISECONDS, new InputQueue());
    private final AtomicReference<Preview> pending = new AtomicReference<>();
    private final AtomicBoolean presentQueued = new AtomicBoolean();
    private final Runnable pulse = this::pulse;
    private final Runnable receiverListener = this::receiverChanged;
    private final OnBackInvokedCallback backNavigation = this::onBackPressed;
    private PhoneAccess access;
    private PhoneAccess.Identity identity;
    private SupportClient client;
    private SupportWorkspace workspace;
    private SharedPreferences preferences;
    private volatile SupportClient.Session session;
    private List<SupportClient.Peer> peers = List.of();
    private int connectionStatus = R.string.connecting;
    private String pcName = "", notice = "", workspacePath = "";
    private boolean foreground, busy, refreshing, heartbeatPending, economy, remoteInput = true, fullScreen, paused;
    private boolean checkingUpdate;
    private long nextUpdateCheck;
    private boolean backRegistered;
    private int page, monitor;
    private long lastSessionContact, lastDevicesRefresh;
    private volatile int inputEpoch;
    private volatile SupportClient.Task viewerTask;
    private MobileUi ui;
    private ReceiveSupport receiverUi;
    private TouchSetup touchSetup;
    private boolean receivingPage;
    private Dialog activationDialog;
    private byte[] activationBundle;
    private boolean capturePrompt;
    private LinearLayout root, appBar, navBar;
    private FrameLayout body;
    private DesktopView desktop;
    private RemoteKeyboard keyboard;
    private boolean imeVisible;
    private TextView screenName, screenStatus, screenHint, statusDot;
    private Output saveOutput;
    private Consumer<Uri> uploadPicked;
    private volatile String clipboardSession = "";
    private long clipboardVersion;

    record Preview(SupportClient.Task task, Bitmap bitmap, SupportClient.Geometry layout) {}
    record ImportedAccess(PhoneAccess.Identity identity, byte[] activation) {}
    interface Work<T> { T run() throws Exception; }
    interface Output { void write(Uri target) throws Exception; }

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        getWindow().setNavigationBarContrastEnforced(false);
        setRecentsScreenshotEnabled(false);
        preferences = getSharedPreferences("preferences", MODE_PRIVATE);
        economy = preferences.getBoolean("economy", true);
        access = new PhoneAccess(this);
        ui = new MobileUi(this);
        receiverUi = new ReceiveSupport(this, ui);
        touchSetup = new TouchSetup(this, ui, preferences);
        workspace = new SupportWorkspace(this, ui, preferences);
        installLayout();
        if (PhoneReceiveService.VIEW_SESSION.equals(getIntent().getAction())) openReceiveSupport(); else render();
        loadAccess();
    }

    private void installLayout() {
        root = ui.column();
        root.setBackgroundColor(BACK);
        root.setOnApplyWindowInsetsListener((view, insets) -> {
            Insets system = fullScreen && phoneTarget() ? Insets.NONE
                    : insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
            Insets ime = insets.getInsets(WindowInsets.Type.ime());
            boolean showing = insets.isVisible(WindowInsets.Type.ime());
            if (imeVisible && !showing) hideKeyboard();
            imeVisible = showing;
            root.setPadding(system.left, system.top, system.right, Math.max(system.bottom, ime.bottom));
            navBar.setVisibility(ime.bottom > system.bottom || fullScreen || client == null ? View.GONE : View.VISIBLE);
            return WindowInsets.CONSUMED;
        });
        appBar = ui.row();
        appBar.setBackgroundColor(BAR);
        appBar.setPadding(ui.dp(19), 0, ui.dp(9), 0);
        appBar.addView(ui.text(getString(R.string.app_name), 21, TEXT, true), new LinearLayout.LayoutParams(0, WRAP, 1));
        appBar.addView(ui.iconButton("Settings", getString(R.string.settings), this::settings), new LinearLayout.LayoutParams(ui.dp(44), ui.dp(50)));
        root.addView(appBar, new LinearLayout.LayoutParams(FILL, ui.dp(52)));
        body = new FrameLayout(this);
        root.addView(body, new LinearLayout.LayoutParams(FILL, 0, 1));
        navBar = ui.row();
        navBar.setBackgroundColor(BAR);
        root.addView(navBar, new LinearLayout.LayoutParams(FILL, ui.dp(73)));
        setContentView(root);
    }

    @Override protected void onStart() {
        super.onStart();
        foreground = true;
        updateBackNavigation();
        lastSessionContact = SystemClock.elapsedRealtime();
        touchSetup.startVisit();
        PhoneReceiveService.listen(receiverListener);
        PhoneReceiveService.setVisible(true);
        armReceiver();
        checkForUpdate();
        receiverChanged();
        main.removeCallbacks(pulse);
        main.post(pulse);
        if (page == 1) startViewer();
    }

    @Override protected void onStop() {
        foreground = false;
        updateBackNavigation();
        if (!capturePrompt) PhoneReceiveService.unlisten(receiverListener);
        PhoneReceiveService.setVisible(false);
        receiverUi.stopShowingNotice();
        touchSetup.dismiss();
        hideKeyboard();
        main.removeCallbacks(pulse);
        stopViewer();
        var target = session;
        if (target != null) io.execute(target::pause);
        super.onStop();
    }

    @Override protected void onDestroy() {
        if (activationDialog != null) {
            activationDialog.setOnDismissListener(null);
            activationDialog.dismiss();
        }
        PhoneReceiveService.unlisten(receiverListener);
        workspace.shutdown();
        io.shutdown();
        inputIo.shutdownNow();
        screenIo.shutdownNow();
        super.onDestroy();
    }

    @Override public void onBackPressed() {
        if (fullScreen && phoneTarget() && remoteInput && !busy && !paused) sendPhoneSystemAction("back");
        else if (fullScreen) toggleFullScreen();
        else if (receivingPage) closeReceiveSupport();
        else if (page != 0) select(0);
        else super.onBackPressed();
    }

    private void updateBackNavigation() {
        boolean needed = foreground && client != null && (page != 0 || receivingPage);
        if (needed == backRegistered) return;
        if (needed) getOnBackInvokedDispatcher().registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, backNavigation);
        else getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(backNavigation);
        backRegistered = needed;
    }

    private void select(int destination) {
        if (client == null) return;
        if (receivingPage) {
            receivingPage = false;
            if (destination == page) { render(); return; }
        }
        if (destination == page) return;
        if (page == 1) { hideKeyboard(); stopViewer(); }
        if (destination == 1 && paused) {
            paused = false;
            lastSessionContact = SystemClock.elapsedRealtime();
            preferences.edit().remove("paused").apply();
            connectionStatus = R.string.reconnecting;
            main.removeCallbacks(pulse);
            main.post(pulse);
            if (session != null) loadWorkspace(session);
        }
        page = destination;
        setFullScreen(destination == 1 && phoneTarget());
        render();
    }

    void render() {
        navBar.removeAllViews();
        for (int i = 0; i < TAB_LABELS.length; i++) {
            final int destination = i;
            navBar.addView(ui.nav(TAB_ICONS[i], getString(TAB_LABELS[i]), page == i, () -> select(destination)), new LinearLayout.LayoutParams(0, FILL, 1));
        }
        appBar.setVisibility(fullScreen ? View.GONE : View.VISIBLE);
        navBar.setVisibility(fullScreen || client == null ? View.GONE : View.VISIBLE);
        body.removeAllViews();
        desktop = null;
        switch (page) {
            case 0 -> {
                if (activationDialog != null) receiverUi.renderActivationBackdrop(body);
                else if (receivingPage || client == null) receiverUi.render(body, identity != null && identity.relay() != null, client != null);
                else computers();
            }
            case 1 -> screen();
            case 2 -> { if (phoneTarget()) phoneFiles(); else workspace.files(body); }
            case 3 -> { if (phoneTarget()) phoneTools(); else workspace.tools(body); }
            default -> throw new IllegalStateException("Unknown page.");
        }
        updateBackNavigation();
        root.requestApplyInsets();
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        if (PhoneReceiveService.VIEW_SESSION.equals(intent.getAction())) openReceiveSupport();
    }

    @Override protected void onResume() {
        super.onResume();
        if (receivingPage || client == null) render();
        var sharing = PhoneReceiveService.state();
        touchSetup.resume(sharing.sharing() || sharing.pendingCapture());
    }

    void openTouchSetup() { touchSetup.open(); }

    void openReceiveSupport() {
        if (page != 0) select(0);
        receivingPage = client != null;
        render();
    }

    void closeReceiveSupport() { receivingPage = false; render(); }

    private void receiverChanged() {
        var state = PhoneReceiveService.state();
        if (capturePrompt && !state.pendingCapture() && !state.sharing()) {
            capturePrompt = false;
            finishActivity(ReceiveSupport.CAPTURE_REQUEST);
            if (!foreground) PhoneReceiveService.unlisten(receiverListener);
        }
        if (!foreground || isFinishing() || isDestroyed()) return;
        if (receivingPage || client == null) render();
        receiverUi.showNotice();
        if (state.pendingCapture() && !capturePrompt) {
            touchSetup.dismiss();
            capturePrompt = true;
            receiverUi.requestCapture();
        }
    }

    @Override public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(requestCode, permissions, results);
        if (requestCode == ReceiveSupport.NOTICE_PERMISSION) armReceiver();
    }

    void enableReceiver() {
        preferences.edit().putBoolean("receiveSupportEnabled", true).apply();
        if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != android.content.pm.PackageManager.PERMISSION_GRANTED)
            requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, ReceiveSupport.NOTICE_PERMISSION);
        else armReceiver();
    }

    private void armReceiver() {
        if (foreground && identity != null && identity.relay() != null
                && preferences.getBoolean("receiveSupportEnabled", false)
                && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == android.content.pm.PackageManager.PERMISSION_GRANTED)
            PhoneReceiveService.arm(this);
    }

    private void checkForUpdate() {
        var current = identity;
        if (!foreground || current == null || current.relay() == null || checkingUpdate ||
                SystemClock.elapsedRealtime() < nextUpdateCheck) return;
        checkingUpdate = true;
        async(() -> AndroidUpdate.check(getApplicationContext(), current.relay()), apk -> {
            checkingUpdate = false;
            var receiver = PhoneReceiveService.state();
            if (apk == null || !foreground || current != identity || busy || capturePrompt ||
                    receiver.sharing() || receiver.pendingCapture() || session != null && connectionStatus == R.string.connected) return;
            // Returning from Android's installer must not immediately prompt again.
            nextUpdateCheck = SystemClock.elapsedRealtime() + TimeUnit.MINUTES.toMillis(1);
            async(() -> { UpdateInstaller.request(this, apk); return null; }, ignored -> {});
        }, ignored -> checkingUpdate = false);
    }

    private boolean phoneTarget() { return session != null && PhoneReceiver.PLATFORM.equals(session.peer().platform()); }

    private void phoneFiles() {
        var content = ui.content(body);
        ui.title(content, getString(R.string.files), null);
        content.addView(ui.text(getString(R.string.open_phone_files_from_screen), 16, MUTED, false));
    }

    private void phoneTools() {
        var content = ui.content(body);
        ui.title(content, getString(R.string.tools), null);
        content.addView(ui.button(getString(R.string.end_support), this::endSupport), new LinearLayout.LayoutParams(FILL, WRAP));
    }

    private void loadAccess() {
        async(() -> {
            var stored = access.load();
            if (stored == null) return null;
            return stored;
        }, loaded -> {
            if (loaded != null) activate(loaded, true);
            if (loaded == null || !loaded.canControl()) loadActivationBundle();
        }, error -> {
            toast(getString(R.string.renew_phone_access));
            loadActivationBundle();
        });
    }

    private void activate(PhoneAccess.Identity loaded, boolean restore) {
        if (!loaded.canControl()) {
            identity = loaded;
            client = null;
            peers = List.of();
            refreshing = false;
            receivingPage = false;
            page = 0;
            armReceiver();
            checkForUpdate();
            render();
            return;
        }
        async(() -> new SupportClient(this, loaded), ready -> {
            identity = loaded;
            client = ready;
            peers = List.of();
            refreshing = false;
            notice = "";
            armReceiver();
            checkForUpdate();
            render();
            refresh();
            if (restore) async(() -> ready.restore(access.read("session")), saved -> {
                if (ready != client || session != null || busy) return;
                if (saved == null || removedComputers().contains(saved.peer().fingerprint())) {
                    access.clearSession();
                    preferences.edit().remove("paused").apply();
                } else useSession(saved);
            }, error -> access.clearSession());
        });
    }

    private void loadActivationBundle() {
        async(() -> {
            if (!access.canActivate()) return null;
            try (var stream = getAssets().open("controller-activation.rdphone")) {
                return stream.readNBytes(ProtectedPhoneSetup.MAX_BYTES + 1);
            } catch (java.io.FileNotFoundException absent) { return null; }
        }, setup -> {
            activationBundle = setup;
            if (setup != null && !BuildConfig.MOBILE_CONTROLLER_KEY_SHA256.equals(
                    preferences.getString(SKIPPED_ACTIVATION_KEY, "")))
                promptControllerActivation(setup);
        });
    }

    private void promptControllerActivation(byte[] setup) {
        if (activationDialog != null || session != null || busy || capturePrompt || PhoneReceiveService.state().sharing()) return;
        touchSetup.dismiss();
        activationDialog = ControllerActivation.create(this, ui, access, setup,
                () -> preferences.edit().putString(SKIPPED_ACTIVATION_KEY, BuildConfig.MOBILE_CONTROLLER_KEY_SHA256).apply(),
                loaded -> activate(loaded, false));
        activationDialog.setOnDismissListener(ignored -> { activationDialog = null; render(); });
        render();
        activationDialog.show();
    }

    private void computers() {
        var layout = ui.content(body);
        ui.title(layout, getString(R.string.devices), ui.refreshButton(refreshing, this::refresh));
        ui.space(layout, 12);
        if (client == null) {
            layout.addView(ui.text(notice.isEmpty() ? getString(R.string.enroll_phone) : notice, 16, MUTED, false));
            ui.space(layout, 21);
            layout.addView(ui.button(getString(R.string.set_up_phone_access), this::settings), new LinearLayout.LayoutParams(FILL, WRAP));
            receiveButton(layout);
            return;
        }
        layout.addView(ui.text(identity.computers().isEmpty() ? getString(R.string.available) : getString(R.string.your_devices), 17, MUTED, true));
        ui.space(layout, 14);
        ui.divider(layout);
        if (session != null) {
            ui.item(layout, "Devices", pcName.isEmpty() ? session.peer().name() : pcName, getString(connectionStatus), () -> select(1));
        }
        var computers = PhoneComputers.merge(identity.computers(), peers, removedComputers());
        for (var item : computers) {
            var peer = knownAddress(item.peer());
            if (session != null && peer.fingerprint().equals(session.peer().fingerprint())) continue;
            ui.item(layout, "Devices", peer.name(), item.online() ? getString(peer.routeLabel()) : getString(R.string.offline),
                    () -> connectOptions(peer, item.wake(), item.online()), anchor -> computerMenu(anchor, peer));
        }
        if (session == null && computers.isEmpty()) {
            ui.space(layout, 16);
            layout.addView(ui.text(refreshing ? getString(R.string.looking_for_devices) : getString(R.string.no_available_devices), 16, MUTED, false));
        }
        if (!notice.isEmpty()) {
            ui.space(layout, 12);
            layout.addView(ui.text(notice, 14, MUTED, false));
        }
        ui.space(layout, 24);
        layout.addView(ui.button(getString(R.string.connect_by_address), this::manualAddress), new LinearLayout.LayoutParams(FILL, WRAP));
        receiveButton(layout);
    }

    private Set<String> removedComputers() {
        return preferences.getStringSet(REMOVED_COMPUTERS, Set.of());
    }

    private void computerMenu(View anchor, SupportClient.Peer peer) {
        var menu = new PopupMenu(this, anchor, Gravity.END);
        menu.getMenu().add(R.string.remove_device);
        menu.setOnMenuItemClickListener(item -> {
            new AlertDialog.Builder(this).setTitle(getString(R.string.remove_device_title, peer.name()))
                    .setMessage(R.string.remove_device_prompt)
                    .setNegativeButton(R.string.cancel, null)
                    .setPositiveButton(R.string.remove, (dialog, button) -> {
                        var active = session;
                        if (active != null && peer.fingerprint().equals(active.peer().fingerprint())) return;
                        var removed = new HashSet<>(removedComputers());
                        removed.add(peer.fingerprint());
                        preferences.edit().putStringSet(REMOVED_COMPUTERS, removed).apply();
                        render();
                    }).show();
            return true;
        });
        menu.show();
    }

    private void receiveButton(LinearLayout layout) {
        ui.space(layout, 14);
        layout.addView(ui.receiveButton(this::openReceiveSupport), new LinearLayout.LayoutParams(FILL, WRAP));
    }

    private void refresh() {
        if (client == null) { settings(); return; }
        if (refreshing) return;
        var target = client;
        refreshing = true;
        lastDevicesRefresh = SystemClock.elapsedRealtime();
        if (page == 0) render();
        async(target::discover, discovered -> {
            if (target != client) return;
            refreshing = false;
            peers = discovered.peers();
            notice = discovered.notice();
            var current = session;
            if (current != null && !busy && !paused && connectionStatus == R.string.reconnecting
                    && PhoneComputers.invitationReplaced(current.peer(), peers)) {
                page = 0;
                clearSession(current);
            } else if (page == 0) render();
        }, error -> {
            if (target != client) return;
            refreshing = false;
            notice = message(error);
            if (page == 0) render();
        });
    }

    private SupportClient.Peer knownAddress(SupportClient.Peer peer) {
        String value = preferences.getString("wan-" + peer.fingerprint(), null);
        if (value == null) return peer;
        if (value.isBlank()) return peer.withWan("", SupportClient.DEFAULT_PORT);
        try {
            var address = SupportClient.Address.parse(value);
            return peer.withWan(address.host(), address.port());
        } catch (IllegalArgumentException e) { return peer; }
    }

    private void connectOptions(SupportClient.Peer peer, PhoneComputers.Wake wake, boolean online) {
        if (session != null || busy) { toast(getString(R.string.end_before_connecting)); return; }
        if (identity.relay() != null && !peer.invitation().isEmpty()) {
            var dialog = new AlertDialog.Builder(this).setTitle(peer.name()).setMessage(online ? getString(peer.routeLabel()) : getString(R.string.offline))
                    .setPositiveButton(R.string.connect, (d, n) -> pair(peer, "", !online))
                    .setNegativeButton(R.string.cancel, null);
            if (!online && wake != null) dialog.setNeutralButton(R.string.wake, (d, n) -> workspace.wakeForm(false, wake));
            else dialog.setNeutralButton(R.string.wan_address, (d, n) -> wanAddress(peer));
            dialog.show();
        } else {
            EditText code = field(getString(R.string.pairing_code_hint), InputType.TYPE_CLASS_NUMBER | InputType.TYPE_NUMBER_VARIATION_PASSWORD);
            form(peer.name(), code, R.string.connect, () -> pair(peer, value(code), !online));
        }
    }

    private void wanAddress(SupportClient.Peer peer) {
        EditText address = field(getString(R.string.wan_address_hint), InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        address.setText(peer.wanHost().isEmpty() ? "" : peer.wanHost() + ":" + peer.wanPort());
        form(getString(R.string.wan_address), address, R.string.save, () -> {
            if (!value(address).isEmpty()) SupportClient.Address.parse(value(address));
            preferences.edit().putString("wan-" + peer.fingerprint(), value(address)).apply();
            refresh();
        });
    }

    private void manualAddress() {
        if (session != null || busy) { toast(getString(R.string.end_before_connecting)); return; }
        var fields = ui.column();
        EditText host = field(getString(R.string.device_address_hint), InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        EditText credentials = field(getString(R.string.credentials_hint), InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD);
        fields.addView(host);
        fields.addView(credentials);
        form(getString(R.string.connect_by_address), fields, R.string.connect, () -> {
            String addr = value(host);
            if (addr.regionMatches(true, 0, "RD-", 0, 3)) {
                String id = SupportClient.invitation(addr);
                if (id.isEmpty() || identity.relay() == null) throw new IllegalArgumentException(getString(R.string.invalid_support_id));
                pair(new SupportClient.Peer(addr, "", SupportClient.DEFAULT_PORT, "", id, "", SupportClient.DEFAULT_PORT), "");
            } else {
                var endpoint = SupportClient.Address.parse(addr);
                String code = value(credentials), id = SupportClient.invitation(code);
                pair(new SupportClient.Peer(endpoint.host(), endpoint.host(), endpoint.port(), "", id, "", SupportClient.DEFAULT_PORT), code);
            }
        });
    }

    private void pair(SupportClient.Peer peer, String code) {
        pair(peer, code, false);
    }

    private void pair(SupportClient.Peer peer, String code, boolean rediscover) {
        if (busy || client == null || session != null) return;
        busy = true;
        var current = client;
        connectionStatus = R.string.connecting;
        var dialog = new AlertDialog.Builder(this).setTitle(peer.name()).setMessage(R.string.connecting).setCancelable(false).show();
        async(() -> {
            var route = peer;
            if (rediscover) {
                for (var candidate : current.discover().peers()) {
                    if (!candidate.fingerprint().equals(peer.fingerprint())) continue;
                    route = knownAddress(PhoneComputers.withSavedWan(candidate, peer));
                    break;
                }
            }
            var connected = current.pair(route, code);
            try { access.save("session", Wire.utf8(connected.saved().toString())); }
            catch (Exception storageError) {
                try { connected.call("session.end", Wire.json()); } catch (Exception ignored) {}
                throw storageError;
            }
            return connected;
        }, connected -> {
            dialog.dismiss();
            busy = false;
            var removed = new HashSet<>(removedComputers());
            if (removed.remove(connected.peer().fingerprint()))
                preferences.edit().putStringSet(REMOVED_COMPUTERS, removed).apply();
            useSession(connected);
            select(1);
        }, error -> {
            dialog.dismiss();
            busy = false;
            showError(getString(R.string.connection_failed), error);
        });
    }

    private void useSession(SupportClient.Session connected) {
        session = connected;
        lastSessionContact = SystemClock.elapsedRealtime();
        monitor = 0;
        pcName = connected.peer().name();
        paused = preferences.getBoolean("paused", false);
        connectionStatus = paused ? R.string.disconnected_reconnect : R.string.connecting;
        clipboardSession = "";
        clipboardVersion = 0;
        workspacePath = "";
        workspace.reset();
        if (page == 0) render();
        main.removeCallbacks(pulse);
        main.post(pulse);
        if (!paused) loadWorkspace(connected);
    }

    private void loadWorkspace(SupportClient.Session connected) {
        if (phoneTarget()) return;
        async(() -> Wire.object(connected.call("status", Wire.json())), result -> {
            if (session != connected) return;
            workspacePath = result.optString("workspace");
            if (page == 2) render();
        }, ignored -> {});
    }

    private void pulse() {
        if (!foreground || isDestroyed()) return;
        long now = SystemClock.elapsedRealtime();
        if (client != null && !busy && !refreshing && devicesRefreshDue(page == 0 && !receivingPage, lastDevicesRefresh, now))
            refresh();
        var current = session;
        if (phoneTarget() && !paused && !busy && now - lastSessionContact >= PhoneReceiver.IDLE_MS) {
            finishPhoneSession(current);
        } else if (current != null && !heartbeatPending && !paused) {
            heartbeatPending = true;
            async(() -> Wire.object(current.heartbeat.call("session.heartbeat", Wire.json())), data -> {
                heartbeatPending = false;
                if (session != current || !foreground || paused) return;
                lastSessionContact = SystemClock.elapsedRealtime();
                pcName = data.optString("machine", current.peer().name());
                setStatus(R.string.connected);
                if (page == 1) startViewer();
            }, error -> {
                heartbeatPending = false;
                if (session != current || !foreground || paused) return;
                if (phoneTarget() && phoneSessionEnded(error)) finishPhoneSession(current);
                else if (error instanceof SupportClient.Rejected r && ("access_denied".equals(r.code) || "mobile_unavailable".equals(r.code))) {
                    clearSession(current);
                    toast(message(error));
                } else {
                    // A relay 404 can also mean the PC is briefly offline. Check for a new invitation.
                    boolean check = error instanceof DesktopTransport.MissingInvitation &&
                            (connectionStatus != R.string.reconnecting || now - lastDevicesRefresh >= 15_000);
                    setStatus(R.string.reconnecting);
                    if (check) refresh();
                }
            });
        }
        main.postDelayed(pulse, 5000);
    }

    static boolean devicesRefreshDue(boolean showingDevices, long lastRefresh, long now) {
        return showingDevices && now - lastRefresh >= DEVICE_REFRESH_INTERVAL_MS;
    }

    private void setStatus(int status) {
        if (status == connectionStatus && (screenName == null || pcName.equals(screenName.getText().toString()))) return;
        connectionStatus = status;
        if (page == 0) render();
        else if (page == 1 && session != null && screenName != null) updateStrip();
    }

    private void updateStrip() {
        boolean connected = connectionStatus == R.string.connected;
        screenName.setText(pcName);
        screenStatus.setText(connectionStatus);
        screenStatus.setTextColor(connected ? GREEN : MUTED);
        statusDot.setBackground(ui.shape(connected ? GREEN : MUTED, 0, 12));
    }

    void endSupport() {
        var current = session;
        if (current == null || busy) { toast(getString(R.string.connect_to_device_first)); return; }
        new AlertDialog.Builder(this).setTitle(getString(R.string.end_support_title, pcName))
                .setMessage(R.string.end_support_prompt)
                .setNegativeButton(R.string.cancel, null).setPositiveButton(R.string.end_support, (d, n) -> {
                    busy = true;
                    stopViewer();
                    async(() -> current.call("session.end", Wire.json()), ignored -> {
                        busy = false;
                        clearSession(current);
                        select(0);
                        refresh();
                    }, error -> {
                        busy = false;
                        if (error instanceof DesktopTransport.MissingInvitation ||
                                error instanceof SupportClient.Rejected r && "access_denied".equals(r.code)) {
                            clearSession(current);
                            select(0);
                            refresh();
                        } else {
                            showError(getString(R.string.end_support_failed), error);
                            if (page == 1) startViewer();
                        }
                    });
                }).show();
    }

    private void clearSession(SupportClient.Session current) {
        if (session != current) return;
        hideKeyboard();
        keyboard = null;
        setFullScreen(false);
        session = null;
        stopViewer();
        io.execute(current::pause);
        access.clearSession();
        paused = false;
        preferences.edit().remove("paused").apply();
        workspace.reset();
        render();
    }

    private static boolean phoneSessionEnded(Exception error) {
        return error instanceof SupportClient.Rejected refusal &&
                (PhoneReceiver.SESSION_ENDED.equals(refusal.code) || "access_denied".equals(refusal.code));
    }

    private void finishPhoneSession(SupportClient.Session current) {
        if (session != current) return;
        page = 0;
        var available = new ArrayList<>(peers);
        available.removeIf(peer -> peer.fingerprint().equals(current.peer().fingerprint()));
        peers = available;
        clearSession(current);
        main.postDelayed(() -> {
            if (foreground && page == 0 && session == null) refresh();
        }, PhoneReceiver.CLOSE_GRACE_MS);
    }

    private void screen() {
        var layout = ui.column();
        body.addView(layout, new FrameLayout.LayoutParams(FILL, FILL));
        screenName = screenStatus = statusDot = null;
        if (session != null && !fullScreen) {
            var strip = ui.row();
            strip.setBackgroundColor(BAR);
            strip.setPadding(ui.dp(14), 0, ui.dp(14), 0);
            statusDot = ui.text("", 1, TEXT, false);
            strip.addView(statusDot, new LinearLayout.LayoutParams(ui.dp(12), ui.dp(12)));
            screenName = ui.text("", 16, TEXT, true);
            var nameSpec = new LinearLayout.LayoutParams(0, WRAP, 1); nameSpec.leftMargin = ui.dp(10);
            strip.addView(screenName, nameSpec);
            screenStatus = ui.text("", 15, GREEN, false);
            strip.addView(screenStatus);
            updateStrip();
            layout.addView(strip, new LinearLayout.LayoutParams(FILL, ui.dp(39)));
            ui.divider(layout);
        }
        var picture = new FrameLayout(this);
        desktop = new DesktopView(this, this::sendPointerInput);
        desktop.control(remoteInput);
        desktop.touchTarget(phoneTarget());
        picture.addView(desktop, new FrameLayout.LayoutParams(FILL, FILL));
        keyboard = new RemoteKeyboard(this, this::sendTypingInput);
        picture.addView(keyboard, new FrameLayout.LayoutParams(1, 1));
        screenHint = ui.text(session == null ? getString(R.string.connect_to_view_screen) : getString(R.string.waiting_for_screen), 16, MUTED, false);
        screenHint.setGravity(Gravity.CENTER);
        screenHint.setPadding(ui.dp(20), 0, ui.dp(20), 0);
        picture.addView(screenHint, new FrameLayout.LayoutParams(FILL, FILL, Gravity.CENTER));
        layout.addView(picture, new LinearLayout.LayoutParams(FILL, 0, 1));
        ui.divider(layout);
        if (fullScreen && phoneTarget()) {
            layout.addView(ui.phoneNavigation(this::sendPhoneSystemAction, this::toggleFullScreen),
                    new LinearLayout.LayoutParams(FILL, ui.dp(48)));
        } else {
            var bar = ui.row();
            bar.setBackgroundColor(BAR);
            bar.addView(ui.toolbar("Keyboard", getString(R.string.keyboard), this::keyboard), new LinearLayout.LayoutParams(0, FILL, 1));
            bar.addView(ui.toolbar("Fit", getString(R.string.fit), desktop::fit), new LinearLayout.LayoutParams(0, FILL, 1));
            bar.addView(ui.toolbar("More", getString(R.string.more), this::screenOptions), new LinearLayout.LayoutParams(0, FILL, 1));
            layout.addView(bar, new LinearLayout.LayoutParams(FILL, ui.dp(68)));
        }
        startViewer();
    }

    private void startViewer() {
        var target = session;
        if (!foreground || page != 1 || target == null || viewerTask != null || busy || paused) return;
        var task = new SupportClient.Task();
        viewerTask = task;
        int selected = monitor;
        boolean limited = economy;
        screenIo.execute(() -> {
            try {
                target.stream(task, selected, limited, (jpeg, geometry) -> decodePreview(task, jpeg, geometry));
            } catch (Exception error) {
                main.post(() -> {
                    if (viewerTask != task || task.cancelled) return;
                    if (phoneTarget() && phoneSessionEnded(error)) finishPhoneSession(target);
                    else if (screenHint != null && screenHint.getVisibility() == View.VISIBLE)
                        screenHint.setText(R.string.waiting_for_screen);
                });
            } finally {
                main.post(() -> {
                    if (viewerTask != task) return;
                    viewerTask = null;
                    main.postDelayed(this::startViewer, 1200);
                });
            }
        });
    }

    private void decodePreview(SupportClient.Task task, byte[] jpeg, SupportClient.Geometry geometry) {
        if (viewerTask != task || task.cancelled) return;
        Bitmap bitmap = BitmapFactory.decodeByteArray(jpeg, 0, jpeg.length);
        if (bitmap == null) return;
        Preview prior = pending.getAndSet(new Preview(task, bitmap, geometry));
        if (prior != null) prior.bitmap().recycle();
        if (presentQueued.compareAndSet(false, true)) main.post(this::showPreview);
    }

    private void showPreview() {
        presentQueued.set(false);
        Preview frame = pending.getAndSet(null);
        if (frame == null) return;
        if (frame.task() != viewerTask || desktop == null) { frame.bitmap().recycle(); return; }
        lastSessionContact = SystemClock.elapsedRealtime();
        desktop.setFrame(frame.bitmap(), frame.layout());
        screenHint.setVisibility(View.GONE);
    }

    private void stopViewer() {
        var old = viewerTask;
        viewerTask = null;
        if (old != null) io.execute(old::close);
        var current = session;
        if (current != null) io.execute(current.input::close);
        resetInputQueue();
        Preview last = pending.getAndSet(null);
        if (last != null) last.bitmap().recycle();
    }

    private void resetInputQueue() {
        inputEpoch++;
        inputIo.getQueue().clear();
        if (keyboard != null) keyboard.resetContext();
    }

    private void sendInput(JSONObject input) {
        var target = session;
        if (target == null || !remoteInput || !foreground || page != 1) return;
        int epoch = inputEpoch;
        Runnable send = () -> {
            if (target != session || epoch != inputEpoch) return;
            try {
                target.input.call("ui.input", input);
            } catch (Exception e) {
                main.post(() -> {
                    if (target == session && epoch == inputEpoch) {
                        resetInputQueue();
                        toast(message(e));
                    }
                });
            }
        };
        try {
            inputIo.execute("move".equals(input.optString("kind")) ? new InputQueue.Move(send, target, epoch) : send);
        } catch (java.util.concurrent.RejectedExecutionException overflow) {
            resetInputQueue();
            io.execute(target.input::close);
        }
    }

    private void sendPointerInput(JSONObject input) {
        var kind = input.optString("kind");
        if (keyboard != null && keyboard.getVisibility() == View.VISIBLE && (kind.equals("batch") || kind.equals("up") || kind.equals("touch")))
            keyboard.resetContext();
        sendInput(input);
    }

    private void sendTypingInput(JSONObject input) {
        if (desktop != null) desktop.revealTypingTarget();
        sendInput(input);
    }

    private void keyboard() {
        if (session == null || !remoteInput || paused || busy) { toast(getString(R.string.keyboard_needs_input)); return; }
        if (keyboard.getVisibility() == View.VISIBLE) { hideKeyboard(); return; }
        desktop.keyboardVisible(true);
        keyboard.show();
    }

    private void hideKeyboard() {
        if (desktop != null) desktop.keyboardVisible(false);
        if (keyboard != null && keyboard.getVisibility() == View.VISIBLE) keyboard.hide();
    }

    private void screenOptions() {
        if (session == null) { toast(getString(R.string.connect_to_device_first)); return; }
        if (phoneTarget()) { phoneScreenOptions(); return; }
        String[] actions = ui.strings(R.string.choose_monitor, fullScreen ? R.string.exit_full_screen : R.string.full_screen,
                R.string.refresh_screen, R.string.save_screenshot, R.string.keyboard_shortcuts, R.string.scroll_up, R.string.scroll_down,
                remoteInput ? R.string.view_only : R.string.enable_input, R.string.send_phone_clipboard,
                R.string.copy_remote_clipboard, R.string.disconnect);
        new AlertDialog.Builder(this).setTitle(pcName).setItems(actions, (d, n) -> {
            switch (n) {
                case 0 -> monitors();
                case 1 -> toggleFullScreen();
                case 2 -> rpc("screen.refresh", Wire.json(), ignored -> {});
                case 3 -> screenshot();
                case 4 -> shortcuts();
                case 5 -> desktop.scroll(480);
                case 6 -> desktop.scroll(-480);
                case 7 -> { remoteInput = !remoteInput; desktop.control(remoteInput); if (!remoteInput) hideKeyboard(); restartViewer(); }
                case 8 -> sendClipboard();
                case 9 -> readClipboard();
                case 10 -> disconnect();
                default -> { }
            }
        }).show();
    }

    private void phoneScreenOptions() {
        String[] actions = ui.strings(R.string.back, R.string.home, R.string.overview, R.string.notifications, R.string.quick_settings,
                fullScreen ? R.string.exit_full_screen : R.string.full_screen, R.string.save_screenshot,
                remoteInput ? R.string.view_only : R.string.enable_input, R.string.disconnect);
        new AlertDialog.Builder(this).setTitle(pcName).setItems(actions, (d, n) -> {
            switch (n) {
                case 0, 1, 2, 3, 4 -> sendPhoneSystemAction(actions[n].toLowerCase(java.util.Locale.ROOT).replace(' ', '_'));
                case 5 -> toggleFullScreen();
                case 6 -> screenshot();
                case 7 -> { remoteInput = !remoteInput; desktop.control(remoteInput); if (!remoteInput) hideKeyboard(); restartViewer(); }
                case 8 -> disconnect();
                default -> { }
            }
        }).show();
    }

    private void sendPhoneSystemAction(String action) { sendInput(Wire.json("kind", "system", "action", action)); }

    private void restartViewer() { stopViewer(); if (desktop != null) desktop.clear(); startViewer(); }

    private void toggleFullScreen() {
        hideKeyboard();
        stopViewer();
        setFullScreen(!fullScreen);
        render();
    }

    private void setFullScreen(boolean enabled) {
        if (fullScreen == enabled) return;
        fullScreen = enabled;
        var window = getWindow();
        if (phoneTarget()) {
            window.setDecorFitsSystemWindows(!enabled);
            var attributes = window.getAttributes();
            attributes.layoutInDisplayCutoutMode = enabled ? WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
                    : WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_DEFAULT;
            window.setAttributes(attributes);
        }
        var controller = window.getInsetsController();
        if (controller != null) {
            if (enabled) {
                // Keep Android's Back gesture active while the phone viewer hides the system bars.
                controller.setSystemBarsBehavior(phoneTarget() ? android.view.WindowInsetsController.BEHAVIOR_DEFAULT
                        : android.view.WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                controller.hide(WindowInsets.Type.systemBars());
            } else controller.show(WindowInsets.Type.systemBars());
        }
    }

    private void monitors() {
        rpc("monitors", Wire.json(), answer -> {
            if (!(answer instanceof JSONArray list)) return;
            var values = new ArrayList<Integer>();
            var options = new ArrayList<String>();
            for (int i = 0; i < list.length(); i++) {
                JSONObject entry = list.optJSONObject(i);
                if (entry == null) continue;
                int id = entry.optInt("index");
                values.add(id);
                options.add(getString(R.string.display_option, id + 1, entry.optInt("width"), entry.optInt("height")));
            }
            values.add(-1);
            options.add(getString(R.string.all_displays));
            new AlertDialog.Builder(this).setTitle(R.string.monitor).setSingleChoiceItems(options.toArray(String[]::new), values.indexOf(monitor),
                    (dialog, index) -> { dialog.dismiss(); monitor = values.get(index); restartViewer(); }).show();
        });
    }

    private void shortcuts() {
        if (!remoteInput) return;
        String[] keys = {getString(R.string.key_enter), "Tab", getString(R.string.key_escape), getString(R.string.key_backspace),
                getString(R.string.key_delete), "Ctrl+A", "Ctrl+C", "Ctrl+V", "Ctrl+Z", "Alt+Tab", "Win+E", getString(R.string.key_ctrl_alt_delete)};
        int[][] virtualKeys = {{13}, {9}, {27}, {8}, {46}, {17, 65}, {17, 67}, {17, 86}, {17, 90}, {18, 9}, {91, 69}};
        new AlertDialog.Builder(this).setTitle(R.string.keyboard_shortcuts).setItems(keys, (d, choice) -> {
            if (keyboard != null) keyboard.resetContext();
            if (choice >= virtualKeys.length) { sendInput(Wire.json("kind", "secureAttention")); return; }
            var batch = new JSONArray();
            int[] selected = virtualKeys[choice];
            for (int key : selected) batch.put(Wire.json("kind", "keyDown", "virtualKey", key));
            for (int i = selected.length - 1; i >= 0; i--) batch.put(Wire.json("kind", "keyUp", "virtualKey", selected[i]));
            sendInput(Wire.json("kind", "batch", "events", batch));
        }).show();
    }

    private void screenshot() {
        rpc("screenshot", Wire.json("monitor", monitor, "maxWidth", 1920, "quality", 90), answer -> {
            if (answer instanceof JSONObject image) {
                byte[] jpeg = Wire.unbase64(image.optString("data"));
                saveAs("RemoteDebugger-" + System.currentTimeMillis() + ".jpg", "image/jpeg", target -> {
                    try (var stream = getContentResolver().openOutputStream(target)) {
                        if (stream == null) throw new IOException(getString(R.string.cannot_open_location));
                        stream.write(jpeg);
                    }
                });
            }
        });
    }

    private void disconnect() {
        var target = session;
        if (target == null) return;
        paused = true;
        hideKeyboard();
        stopViewer();
        async(() -> {
            target.pause();
            return target.call("session.disconnect", Wire.json());
        }, result -> {
            preferences.edit().putBoolean("paused", true).apply();
            setStatus(R.string.disconnected_reconnect);
            select(0);
        }, error -> {
            paused = false;
            showError(getString(R.string.disconnect_failed), error);
            startViewer();
        });
    }

    private String clipboardId(SupportClient.Session target) throws Exception {
        if (clipboardSession.isEmpty()) {
            var reply = Wire.object(target.call("clipboard.begin", Wire.json()));
            clipboardSession = reply.optString("session");
            if (clipboardSession.isEmpty()) throw new IOException(getString(R.string.cannot_start_clipboard));
        }
        return clipboardSession;
    }

    private void readClipboard() {
        var target = session;
        if (target == null) return;
        async(() -> Wire.object(target.call("clipboard.read", Wire.json("session", clipboardId(target), "after", 0))), result -> {
            if (session != target) return;
            var change = result.optJSONObject("change");
            if (change == null) { toast(getString(R.string.copy_on_remote_first)); return; }
            getSystemService(ClipboardManager.class).setPrimaryClip(ClipData.newPlainText(getString(R.string.app_name), change.optString("text")));
            toast(getString(R.string.copied_from, pcName));
        });
    }

    private void sendClipboard() {
        var target = session;
        var clip = getSystemService(ClipboardManager.class).getPrimaryClip();
        if (target == null || clip == null || clip.getItemCount() == 0 || clip.getItemAt(0).getText() == null) { toast(getString(R.string.phone_clipboard_empty)); return; }
        String text = clip.getItemAt(0).getText().toString();
        if (text.length() > 512 * 1024) { toast(getString(R.string.clipboard_too_large)); return; }
        long version = ++clipboardVersion;
        async(() -> target.call("clipboard.write", Wire.json("session", clipboardId(target), "version", version, "text", text)),
                answer -> { if (session == target) toast(getString(R.string.sent_to, pcName)); });
    }

    void settings() {
        var layout = ui.column();
        layout.setPadding(ui.dp(22), ui.dp(12), ui.dp(22), ui.dp(6));
        String status = getString(R.string.windows_approval_required);
        if (identity != null) {
            var date = DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM)
                    .withLocale(getResources().getConfiguration().getLocales().get(0)).withZone(ZoneId.systemDefault());
            status = getString(identity.canControl() ? R.string.phone_authorized_until : R.string.receive_only_until,
                    date.format(Instant.ofEpochSecond(identity.expires())));
        }
        layout.addView(ui.text(status, 15, MUTED, false));
        ui.space(layout, 12);
        var dialog = new AlertDialog.Builder(this).setTitle(R.string.settings).setView(layout).setPositiveButton(R.string.done, null).create();
        if (activationBundle != null && client == null) ui.item(layout, "Settings", getString(R.string.activate_control), null, () -> {
            dialog.dismiss();
            promptControllerActivation(activationBundle);
        });
        ui.item(layout, "Files", getString(R.string.create_enrollment_request), null, () -> { dialog.dismiss(); chooseExport(); });
        ui.item(layout, "Files", getString(R.string.import_phone_access), null, () -> {
            if (session != null || busy) { toast(getString(R.string.end_before_changing_access)); return; }
            dialog.dismiss();
            openDocument(IMPORT_ACCESS);
        });
        if (client != null) ui.item(layout, "Network", getString(R.string.relay_economy), getString(economy ? R.string.on : R.string.off), () -> {
            economy = !economy;
            preferences.edit().putBoolean("economy", economy).apply();
            if (page == 1) restartViewer();
            dialog.dismiss(); settings();
        });
        if (identity != null) ui.item(layout, "Settings", getString(R.string.forget_phone_access), null, () -> {
            if (session != null || busy) { toast(getString(R.string.end_before_removing_access)); return; }
            dialog.dismiss();
            new AlertDialog.Builder(this).setTitle(R.string.forget_phone_access_title).setMessage(R.string.forget_phone_access_prompt)
                    .setNegativeButton(R.string.cancel, null).setPositiveButton(R.string.forget, (d, n) -> async(() -> { access.forget(); return null; }, result -> {
                        PhoneReceiveService.stop(this);
                        identity = null; client = null; activationBundle = null; peers = List.of();
                        notice = ""; refreshing = false; receivingPage = false; page = 0; render();
                    })).show();
        });
        dialog.show();
    }

    private void chooseExport() {
        async(access::request, bytes -> {
            saveOutput = uri -> {
                try (var stream = getContentResolver().openOutputStream(uri)) {
                    if (stream == null) throw new IOException(getString(R.string.cannot_create_request));
                    stream.write(bytes);
                }
            };
            createDocument(EXPORT_ACCESS, "RemoteDebugger.rdphone-request", "application/octet-stream");
        });
    }

    private void openDocument(int request) {
        startActivityForResult(new Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*"), request);
    }

    void chooseUpload(Consumer<Uri> action) {
        uploadPicked = action;
        openDocument(PICK_UPLOAD);
    }

    void saveAs(String name, String type, Output output) {
        saveOutput = output;
        createDocument(SAVE_OUTPUT, name, type);
    }

    private void createDocument(int request, String name, String type) {
        startActivityForResult(new Intent(Intent.ACTION_CREATE_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE)
                .setType(type).putExtra(Intent.EXTRA_TITLE, name), request);
    }

    @Override protected void onActivityResult(int requestCode, int resultCode, Intent result) {
        super.onActivityResult(requestCode, resultCode, result);
        if (requestCode == TouchSetup.SETTINGS_REQUEST) {
            touchSetup.settingsReturned();
            return;
        }
        if (requestCode == ReceiveSupport.CAPTURE_REQUEST) {
            capturePrompt = false;
            try { PhoneReceiveService.captureResult(this, resultCode == RESULT_OK ? result : null); }
            catch (RuntimeException error) { PhoneReceiveService.stop(this); showError(getString(R.string.could_not_share_phone), error); }
            return;
        }
        Uri uri = resultCode == RESULT_OK && result != null ? result.getData() : null;
        switch (requestCode) {
            case EXPORT_ACCESS, SAVE_OUTPUT -> {
                var action = saveOutput;
                saveOutput = null;
                if (uri != null && action != null) async(() -> { action.write(uri); return null; },
                        ignored -> toast(getString(requestCode == EXPORT_ACCESS ? R.string.enrollment_request_saved : R.string.saved)));
            }
            case IMPORT_ACCESS -> {
                if (uri == null) return;
                async(() -> {
                    try (var stream = getContentResolver().openInputStream(uri)) {
                        if (stream == null) throw new IOException(getString(R.string.cannot_read_access_file));
                        byte[] file = stream.readNBytes(ProtectedPhoneSetup.MAX_BYTES + 1);
                        if (file.length > ProtectedPhoneSetup.MAX_BYTES) throw new UiError.Io(R.string.access_file_too_large);
                        if (!ProtectedPhoneSetup.isProtected(file)) return new ImportedAccess(access.enroll(file), null);
                        if (!access.canActivate()) throw new UiError.Io(R.string.controller_not_approved);
                        return new ImportedAccess(null, file);
                    }
                }, imported -> {
                    if (imported.activation() != null) promptControllerActivation(imported.activation());
                    else { activate(imported.identity(), false); toast(getString(R.string.phone_access_approved)); }
                });
            }
            case PICK_UPLOAD -> {
                var action = uploadPicked;
                uploadPicked = null;
                if (uri != null && action != null) action.accept(uri);
            }
            default -> { }
        }
    }

    SupportClient.Session currentSession() { return paused ? null : session; }
    SupportClient currentClient() { return client; }
    String pcName() { return pcName; }
    String workspacePath() { return workspacePath; }
    boolean showingFiles() { return page == 2; }

    void rpc(String operation, JSONObject args, Consumer<Object> received) {
        var target = currentSession();
        if (target == null) { toast(getString(R.string.connect_to_device_first)); return; }
        async(() -> target.call(operation, args), result -> { if (target == session) received.accept(result); });
    }

    <T> void async(Work<T> work, Consumer<T> success) { async(work, success, problem -> showError(getString(R.string.app_name), problem)); }

    <T> void async(Work<T> work, Consumer<T> success, Consumer<Exception> failure) {
        io.execute(() -> {
            try {
                T result = work.run();
                main.post(() -> { if (!isDestroyed()) try { success.accept(result); } catch (RuntimeException e) { failure.accept(e); } });
            } catch (Exception error) { main.post(() -> { if (!isDestroyed()) failure.accept(error); }); }
        });
    }

    EditText field(String hint, int inputType) {
        var value = new EditText(this);
        value.setHint(hint);
        value.setTextSize(16);
        value.setInputType(inputType);
        return value;
    }

    static String value(EditText field) { return field.getText().toString().trim(); }

    void form(String title, View content, int action, Runnable accepted) {
        var layout = ui.column();
        layout.setPadding(ui.dp(22), ui.dp(9), ui.dp(22), 0);
        layout.addView(content, new LinearLayout.LayoutParams(FILL, WRAP));
        var dialog = new AlertDialog.Builder(this).setTitle(title).setView(layout)
                .setNegativeButton(R.string.cancel, null).setPositiveButton(action, null).create();
        dialog.setOnShowListener(ignored -> dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener(v -> {
            try { accepted.run(); dialog.dismiss(); }
            catch (IllegalArgumentException error) { toast(message(error)); }
        }));
        dialog.show();
    }

    void showError(String title, Exception error) {
        if (!isDestroyed() && !isFinishing()) new AlertDialog.Builder(this).setTitle(title).setMessage(message(error)).setPositiveButton(R.string.ok, null).show();
    }

    private String message(Exception error) {
        if (error instanceof javax.net.ssl.SSLException || error instanceof java.io.EOFException)
            return getString(R.string.connection_closed);
        return UiError.message(this, error, error instanceof SupportClient.Rejected ? R.string.request_rejected : R.string.operation_failed);
    }

    void toast(String message) { Toast.makeText(this, message, Toast.LENGTH_SHORT).show(); }
}
