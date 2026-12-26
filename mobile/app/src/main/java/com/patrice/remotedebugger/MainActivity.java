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
import android.net.ConnectivityManager;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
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
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.IOException;
import java.net.Inet4Address;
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
import java.util.function.BooleanSupplier;
import java.util.function.Consumer;

import static com.patrice.remotedebugger.MobileUi.*;

public final class MainActivity extends Activity {
    private static final String LAN_REMOVALS = "removed-computers";
    private static final long DEVICE_REFRESH_INTERVAL_MS = TimeUnit.MINUTES.toMillis(5);
    private static final long ROSTER_REFRESH_INTERVAL_MS = TimeUnit.SECONDS.toMillis(20);
    private static final long RECONNECT_REFRESH_INTERVAL_MS = TimeUnit.SECONDS.toMillis(15);
    private static final int INTERACTIVE_PULSE_MS = 40;
    private static final int SAVE_OUTPUT = 3, PICK_UPLOAD = 4;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final ExecutorService io = Executors.newFixedThreadPool(4);
    private final ExecutorService screenIo = Executors.newSingleThreadExecutor();
    private final ThreadPoolExecutor inputIo = new ThreadPoolExecutor(1, 1, 0, TimeUnit.MILLISECONDS, new InputQueue());
    private final AtomicReference<Preview> pending = new AtomicReference<>();
    private final AtomicBoolean presentQueued = new AtomicBoolean();
    private final Runnable pulse = this::pulse;
    private final Runnable interactivePulse = this::interactivePulse;
    private long interactiveUntil, pulseNotBefore;
    private boolean interactivePending;
    private final Runnable finishRouteChange = this::updateStrip;
    private final ViewerVideo video = new ViewerVideo();
    private final Runnable videoCheck = this::checkVideo;
    private final Runnable receiverListener = this::receiverChanged;
    private final OnBackInvokedCallback backNavigation = this::onBackPressed;
    private PhoneAccess access;
    private PhoneAccess.Identity identity;
    private SupportClient client;
    private SupportWorkspace workspace;
    private SharedPreferences preferences;
    private volatile SupportClient.Session session;
    private List<SupportClient.Peer> peers = List.of();
    private SupportClient.Peer recheckingPc;
    private int connectionStatus = R.string.connecting;
    private ConnectionRoute screenRoute, controlRoute;
    private String pcName = "", notice = "", workspacePath = "";
    private boolean foreground, busy, refreshing, heartbeatPending, economy, remoteInput = true, fullScreen, paused;
    private boolean checkingUpdate, canLockScreen, inputAllowed = true;
    private String updateStatus;
    private TextView updateLabel;
    private ScreenLock screenLock;
    private long nextUpdateCheck;
    private boolean backRegistered;
    private int page, monitor;
    private long lastSessionContact, lastDevicesRefresh, lastRosterRefresh;
    private boolean rosterPending;
    private long nextAccessCheck;
    private boolean accessPending;
    private volatile int inputEpoch;
    private volatile SupportClient.Task viewerTask;
    private int heartbeatEpoch;
    private final Set<Network> readyLans = new HashSet<>();
    private Network defaultWithDns;
    private SupportClient.Session pendingRelay;
    // Wi-Fi loss can precede the default route change. A DNS miss in that gap is cached.
    private final ConnectivityManager.NetworkCallback defaultCallback = new ConnectivityManager.NetworkCallback() {
        @Override public void onLinkPropertiesChanged(Network network, LinkProperties links) {
            defaultWithDns = links.getDnsServers().isEmpty() ? null : network;
            if (defaultWithDns != null) resumeRelay();
        }

        @Override public void onLost(Network network) {
            if (network.equals(defaultWithDns)) defaultWithDns = null;
        }
    };

    private void resumeRelay() {
        var current = pendingRelay;
        pendingRelay = null;
        if (current == null || current != session || !foreground) return;
        startViewer();
        main.removeCallbacks(pulse);
        main.post(pulse);
    }

    private final ConnectivityManager.NetworkCallback lanCallback = new ConnectivityManager.NetworkCallback() {
        @Override public void onLinkPropertiesChanged(Network network, LinkProperties links) {
            if (links.getLinkAddresses().stream().noneMatch(link -> link.getAddress() instanceof Inet4Address)) {
                onLost(network);
                return;
            }
            if (readyLans.add(network) && foreground && !paused && !busy && session != null)
                session.lanAvailable(network, viewerTask);
        }

        @Override public void onLost(Network network) {
            var current = session;
            if (!readyLans.remove(network) || !readyLans.isEmpty() || !foreground || paused || busy ||
                    current == null || !current.lanLost(screenRoute)) return;
            heartbeatEpoch++;
            heartbeatPending = false;
            main.removeCallbacks(pulse);
            stopViewer();
            setStatus(R.string.reconnecting);
            io.execute(() -> {
                current.heartbeat.close();
                main.post(() -> {
                    if (foreground && session == current) {
                        pendingRelay = current;
                        if (defaultWithDns != null && !network.equals(defaultWithDns)) resumeRelay();
                        else main.postDelayed(MainActivity.this::resumeRelay, 5000);
                    }
                });
            });
        }
    };
    private MobileUi ui;
    private ChatGptAuth chatAuth;
    private ChatGptAccount chatAccount;
    private ChatGptPanel chatPanel;
    private LinearLayout viewerArea, viewerTools;
    private ChatGptTask chatTask;
    private ReceiveSupport receiverUi;
    private PairingUi pairing;
    private boolean loadingAccess = true;
    private TouchSetup touchSetup;
    private boolean receivingPage;
    private boolean capturePrompt;
    private LinearLayout root;
    private FrameLayout body, pauseAction;
    private DesktopView desktop;
    private DesktopView.Viewport viewport;
    private RemoteKeyboard keyboard;
    private boolean imeVisible;
    private TextView screenName, screenStatus, screenHint, statusDot;
    private Output saveOutput;
    private Consumer<Uri> uploadPicked;
    private volatile String clipboardSession = "";
    private long clipboardVersion;

    record Preview(SupportClient.Task task, Bitmap bitmap, SupportClient.Geometry layout, ConnectionRoute route) {}
    interface Work<T> { T run() throws Exception; }
    interface InputAction { void send(SupportClient.Session target, int epoch) throws Exception; }
    interface Output { void write(Uri target) throws Exception; }

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().setNavigationBarContrastEnforced(false);
        setRecentsScreenshotEnabled(false);
        preferences = getSharedPreferences("preferences", MODE_PRIVATE);
        economy = preferences.getBoolean("economy", true);
        access = new PhoneAccess(this);
        chatAuth = new ChatGptAuth(this);
        ui = new MobileUi(this);
        chatAccount = new ChatGptAccount(this, ui, chatAuth, () -> {
            stopChatGpt();
            if (chatPanel != null) chatPanel.accountChanged(chatAuth.signedIn(), chatAccount.pending());
        });
        receiverUi = new ReceiveSupport(this, ui);
        pairing = new PairingUi(this, ui, access, loaded -> activate(loaded, false), this::refresh);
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
            return WindowInsets.CONSUMED;
        });
        body = new FrameLayout(this);
        root.addView(body, new LinearLayout.LayoutParams(FILL, FILL));
        setContentView(root);
    }

    @Override protected void onStart() {
        super.onStart();
        foreground = true;
        nextAccessCheck = 0;
        if (session != null) session.suspendAccess();
        pairing.visible(true);
        getSystemService(ConnectivityManager.class).registerDefaultNetworkCallback(defaultCallback, main);
        getSystemService(ConnectivityManager.class).registerNetworkCallback(new NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET).build(), lanCallback, main);
        updateBackNavigation();
        lastSessionContact = SystemClock.elapsedRealtime();
        touchSetup.startVisit();
        PhoneReceiveService.listen(receiverListener);
        armReceiver();
        checkForUpdate();
        receiverChanged();
        main.removeCallbacks(pulse);
        main.post(pulse);
        if (page == 1) startViewer();
    }

    @Override protected void onPause() {
        stopChatGpt();
        super.onPause();
    }

    @Override protected void onStop() {
        foreground = false;
        pairing.visible(false);
        getSystemService(ConnectivityManager.class).unregisterNetworkCallback(defaultCallback);
        defaultWithDns = null;
        pendingRelay = null;
        getSystemService(ConnectivityManager.class).unregisterNetworkCallback(lanCallback);
        readyLans.clear();
        updateBackNavigation();
        if (!capturePrompt) PhoneReceiveService.unlisten(receiverListener);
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
        chatAccount.cancel();
        pairing.close();
        PhoneReceiveService.unlisten(receiverListener);
        workspace.shutdown();
        io.shutdown();
        inputIo.shutdownNow();
        screenIo.shutdownNow();
        super.onDestroy();
    }

    @Override public void onBackPressed() {
        if (chatPanel != null) { closeChatGpt(); return; }
        if (pairing.active() && pairing.back()) return;
        if (fullScreen && phoneTarget() && remoteInput && inputAllowed && !busy && !paused && liveVideo()) sendPhoneSystemAction("back");
        else if (fullScreen) toggleFullScreen();
        else if (receivingPage) closeReceiveSupport();
        else if (page == 2 && workspace.back()) return;
        else if (page != 0) select(page == 1 ? 0 : 1);
        else super.onBackPressed();
    }

    private void updateBackNavigation() {
        boolean needed = foreground && (pairing.active() || client != null && (page != 0 || receivingPage));
        if (needed == backRegistered) return;
        if (needed) getOnBackInvokedDispatcher().registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, backNavigation);
        else getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(backNavigation);
        backRegistered = needed;
    }

    private void select(int destination) {
        if (client == null || destination != 0 && session == null) return;
        if (receivingPage) {
            receivingPage = false;
            if (destination == page) { render(); return; }
        }
        if (destination == page) return;
        if (page == 1) { hideKeyboard(); stopViewer(); }
        if (destination == 1 && paused) {
            if (session != null) session.suspendAccess();
            nextAccessCheck = 0;
            paused = false;
            lastSessionContact = SystemClock.elapsedRealtime();
            preferences.edit().remove("paused").apply();
            connectionStatus = R.string.reconnecting;
            main.removeCallbacks(pulse);
            main.post(pulse);
            if (session != null) loadWorkspace(session);
        }
        page = destination;
        setFullScreen(false);
        render();
        if (page == 0) pullRoster();
    }

    void render() {
        closeChatGpt();
        viewerArea = viewerTools = null;
        if (desktop != null) viewport = desktop.viewport();
        if (session == null) viewport = null;
        body.removeAllViews();
        desktop = null;
        pauseAction = null;
        screenName = screenStatus = statusDot = screenHint = null;
        if (page == 0) {
            if (pairing.active() || identity == null) {
                if (!pairing.active() && !loadingAccess && foreground) pairing.receive(false);
                if (pairing.active()) body.addView(pairing.page, new FrameLayout.LayoutParams(FILL, FILL));
                else body.addView(ui.pageHeader(getString(R.string.receive_support), null));
            }
            else if (receivingPage || client == null) receiverUi.render(body, identity != null && identity.relay() != null, client != null);
            else computers();
        } else {
            var layout = ui.column();
            body.addView(layout, new FrameLayout.LayoutParams(FILL, FILL));
            if (!fullScreen) sessionHeader(layout);
            if (page == 1) screen(layout);
            else {
                var content = new FrameLayout(this);
                layout.addView(content, new LinearLayout.LayoutParams(FILL, 0, 1));
                if (page == 2) workspace.files(content);
                else workspace.tools(content);
            }
        }
        root.setKeepScreenOn(pairing.active() || session != null && !paused);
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
        LatencyTrace.refresh();
        if (receivingPage || client == null) render();
        pullRoster();
        offerTouchSetup();
    }

    private void offerTouchSetup() {
        if (!foreground || identity == null || client != null && !receivingPage || pairing.active()) return;
        var sharing = PhoneReceiveService.state();
        touchSetup.resume(sharing.sharing() || sharing.pendingCapture() || !PhoneReceiveService.canReceive(this));
    }

    void openTouchSetup() { touchSetup.open(); }

    void openReceiveSupport() {
        pairing.close();
        if (page != 0) select(0);
        receivingPage = client != null;
        render();
        offerTouchSetup();
    }

    void closeReceiveSupport() { receivingPage = false; render(); pullRoster(); }

    private void receiverChanged() {
        if (identity != null && !access.enrolled()) { unpaired(); return; }
        var state = PhoneReceiveService.state();
        if (capturePrompt && !state.pendingCapture() && !state.sharing()) {
            capturePrompt = false;
            finishActivity(ReceiveSupport.CAPTURE_REQUEST);
            if (!foreground) PhoneReceiveService.unlisten(receiverListener);
        }
        if (!foreground || isFinishing() || isDestroyed()) return;
        if (state.pendingCapture() || state.sharing()) pairing.close();
        if (page == 0) render();
        receiverUi.showNotice();
        if (state.pendingCapture() && !capturePrompt) {
            touchSetup.dismiss();
            capturePrompt = true;
            receiverUi.requestCapture();
        }
    }

    @Override public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(requestCode, permissions, results);
        if (requestCode == ReceiveSupport.NOTICE_PERMISSION) {
            armReceiver();
            if (page == 0) render();
        }
    }

    void enableReceiver() {
        boolean requested = preferences.getBoolean("receiveSupportEnabled", false);
        preferences.edit().putBoolean("receiveSupportEnabled", true).apply();
        if (PhoneReceiveService.canReceive(this)) armReceiver();
        else if (requested && !shouldShowRequestPermissionRationale(Manifest.permission.POST_NOTIFICATIONS))
            startActivity(new Intent(android.provider.Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                    .putExtra(android.provider.Settings.EXTRA_APP_PACKAGE, getPackageName()));
        else
            requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, ReceiveSupport.NOTICE_PERMISSION);
    }

    void armReceiver() {
        if (foreground && !pairing.renewing() && identity != null && identity.relay() != null
                && preferences.getBoolean("receiveSupportEnabled", false)
                && PhoneReceiveService.canReceive(this))
            PhoneReceiveService.arm(this);
    }

    private void checkForUpdate() {
        var current = identity;
        if (!foreground || current == null || current.relay() == null || checkingUpdate ||
                SystemClock.elapsedRealtime() < nextUpdateCheck) return;
        checkingUpdate = true;
        showUpdateStatus(getString(R.string.update_checking));
        async(() -> AndroidUpdate.check(getApplicationContext(), current.relay()), release -> {
            checkingUpdate = false;
            if (current != identity) { checkForUpdate(); return; }
            showUpdateStatus(release == null ? getString(R.string.update_current) :
                    getString(R.string.update_available, release.version()));
            var receiver = PhoneReceiveService.state();
            if (release == null || !foreground || busy || capturePrompt ||
                    receiver.sharing() || receiver.pendingCapture() || session != null) return;
            // Returning from Android's installer must not immediately prompt again.
            nextUpdateCheck = SystemClock.elapsedRealtime() + TimeUnit.MINUTES.toMillis(1);
            async(() -> { UpdateInstaller.request(this, release.apk()); return null; }, ignored -> {});
        }, ignored -> {
            checkingUpdate = false;
            if (current == identity) showUpdateStatus(getString(R.string.update_failed));
            else checkForUpdate();
        });
    }

    private void showUpdateStatus(String status) {
        updateStatus = status;
        if (updateLabel != null) updateLabel.setText(status);
    }

    private boolean phoneTarget() { return session != null && PhoneReceiver.PLATFORM.equals(session.peer().platform()); }

    private void loadAccess() {
        async(access::load, loaded -> {
            if (loaded != null) activate(loaded, true);
            else { loadingAccess = false; render(); }
        }, error -> {
            toast(getString(R.string.renew_phone_access));
            loadingAccess = false;
            render();
        });
    }

    private void activate(PhoneAccess.Identity loaded, boolean restore) {
        pairing.close();
        recheckingPc = null;
        nextAccessCheck = 0;
        receivingPage = false;
        if (!loaded.canControl()) {
            loadingAccess = false;
            identity = loaded;
            client = null;
            peers = List.of();
            refreshing = false;
            page = 0;
            armReceiver();
            checkForUpdate();
            render();
            offerTouchSetup();
            return;
        }
        loadingAccess = true;
        async(() -> {
            var controller = new SupportClient(this, loaded);
            access.loadComputers(loaded, controller.ownReceiver);
            // Bind the delegated signer to this receiver before any mobile status check or session restore.
            if (loaded.relay() != null) try { controller.syncDevices(access); }
            catch (Exception offline) { /* Discovery and foreground pulls retry independently of updates. */ }
            return controller;
        }, ready -> {
            loadingAccess = false;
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
                if (ready != client || session != null || busy || pairing.active()) return;
                if (saved == null || localRemovals().contains(saved.peer().fingerprint()) ||
                        !access.mayRestore(loaded, saved.peer().fingerprint())) {
                    access.clearSession();
                    preferences.edit().remove("paused").apply();
                } else useSession(saved);
            }, error -> {
                if (ready != client || session != null) return;
                if (error instanceof DeviceAccess.Denied denied) {
                    if (denied.revoked) access.clearSession();
                    if (denied.own) unpaired();
                } else if (loaded.relay() == null) access.clearSession();
            });
        });
    }

    private void computers() {
        var devices = ui.column();
        body.addView(devices, new FrameLayout.LayoutParams(FILL, FILL));
        devices.addView(ui.pageHeader(getString(R.string.devices), null, ui.refreshButton(refreshing, this::refresh),
                ui.iconButton("Settings", getString(R.string.settings), this::settings)));
        var scroll = new ScrollView(this);
        devices.addView(scroll, new LinearLayout.LayoutParams(FILL, 0, 1));
        var layout = ui.column();
        layout.setPadding(ui.dp(16), 0, ui.dp(8), ui.dp(16));
        scroll.addView(layout);
        if (session != null) {
            ui.device(layout, session.peer(), pcName, routeLabel(connectionStatus, null, controlRoute, false),
                    connectionStatus == R.string.connected && controlRoute != null,
                    () -> select(1), ui.link(R.string.end_short, RED, this::endSupport), null);
        }
        var computers = access.computers(identity, peers);
        var hidden = localRemovals();
        if (!hidden.isEmpty() && !computers.isEmpty()) computers.removeIf(item -> hidden.contains(item.peer().fingerprint()));
        for (var item : computers) {
            var peer = knownAddress(item.peer());
            if (session != null && peer.fingerprint().equals(session.peer().fingerprint())) continue;
            boolean checking = recheckingPc != null && peer.fingerprint().equals(recheckingPc.fingerprint());
            boolean online = item.online();
            int status = online ? R.string.online : checking ? R.string.unavailable : R.string.offline;
            ui.device(layout, peer, peer.name(), status, online,
                    session == null && PhoneComputers.hasRoute(peer) ? () -> connectOptions(peer, online || checking) : null, null,
                    () -> computerMenu(peer, checking || online ? null : item.wake()));
        }
        if (session == null && computers.isEmpty()) {
            ui.space(layout, 16);
            layout.addView(ui.text(refreshing ? getString(R.string.looking_for_devices) : getString(R.string.no_available_devices), 16, MUTED, false));
        }
        if (!notice.isEmpty()) {
            ui.space(layout, 12);
            layout.addView(ui.text(notice, 14, MUTED, false));
        }
        if (session == null) {
            ui.space(layout, 10);
            if (identity != null && identity.canControl() && identity.relay() != null && !PhoneReceiveService.state().sharing()) {
                var add = ui.option("Phone", getString(R.string.add_phone), null, BLUE, null, () -> {
                    if (busy || session != null || capturePrompt || PhoneReceiveService.state().sharing()) return;
                    pairing.add(identity);
                    render();
                });
                add.setPadding(ui.dp(10), 0, 0, 0);
                layout.addView(add);
            }
            var manual = ui.option("Plus", getString(R.string.connect_by_address), null, BLUE, null, this::manualAddress);
            manual.setPadding(ui.dp(10), 0, 0, 0);
            layout.addView(manual);
        }
        var spec = new LinearLayout.LayoutParams(FILL, WRAP);
        spec.setMargins(ui.dp(11), ui.dp(8), ui.dp(11), ui.dp(10));
        devices.addView(ui.receiveButton(PhoneReceiveService.state(), this::openReceiveSupport), spec);
    }

    private Set<String> localRemovals() {
        return identity.relay() == null ? preferences.getStringSet(LAN_REMOVALS, Set.of()) : Set.of();
    }

    private void hideOnLan(String fingerprint, boolean hidden) {
        var removed = new HashSet<>(localRemovals());
        if (hidden ? removed.add(fingerprint) : removed.remove(fingerprint))
            preferences.edit().putStringSet(LAN_REMOVALS, removed).apply();
    }

    private void computerMenu(SupportClient.Peer peer, PhoneComputers.Wake wake) {
        var menu = ui.sheet(peer.name());
        menu.content.addView(ui.text(getString(PhoneComputers.hasRoute(peer) ? peer.routeLabel() : R.string.offline), 15, MUTED, false));
        ui.space(menu.content, 12);
        if (wake != null) menu.add("Wake on LAN", R.string.wake, () -> workspace.wakeForm(false, wake));
        menu.add("Network", R.string.wan_address, () -> wanAddress(peer));
        int prompt = identity.relay() == null ? R.string.remove_device_local_prompt : R.string.remove_device_prompt;
        menu.add("Close", R.string.remove_device, RED, () -> ui.sheet(getString(R.string.remove_device_title, peer.name()))
                .confirm(prompt, R.string.remove, () -> {
                    var active = session;
                    if (busy || client == null || active != null && peer.fingerprint().equals(active.peer().fingerprint())) return;
                    if (identity.relay() == null) {
                        hideOnLan(peer.fingerprint(), true);
                        render();
                        return;
                    }
                    var target = client;
                    busy = true;
                    async(() -> { target.removeDevice(access, peer.fingerprint()); return null; }, done -> {
                        busy = false;
                        if (target == client) render();
                    }, error -> {
                        busy = false;
                        if (target == client) showError(getString(R.string.remove_device_failed), error);
                    });
                }));
        menu.show();
    }

    private boolean showingDevices() { return page == 0 && !receivingPage && !pairing.active(); }

    private void pullRoster() {
        if (!foreground || !showingDevices() || client == null || identity.relay() == null ||
                refreshing || busy || rosterPending) return;
        var target = client;
        rosterPending = true;
        lastRosterRefresh = SystemClock.elapsedRealtime();
        async(() -> target.syncDevices(access), changed -> {
            rosterPending = false;
            if (changed && target == client && showingDevices()) render();
        }, error -> rosterPending = false);
    }

    private void refresh() {
        if (client == null || refreshing) return;
        var target = client;
        var ended = recheckingPc;
        refreshing = true;
        lastDevicesRefresh = SystemClock.elapsedRealtime();
        if (page == 0) render();
        boolean sync = showingDevices() && !busy && identity.relay() != null;
        if (sync) lastRosterRefresh = lastDevicesRefresh;
        async(() -> {
            var result = PhoneComputers.discoverAfterEnd(ended, target::discover);
            if (sync) try { target.syncDevices(access); }
            catch (Exception error) {
                return new SupportClient.Discovery(result.peers(), UiError.message(this, error, R.string.relay_is_offline));
            }
            return result;
        }, discovered -> {
            if (target != client) return;
            refreshing = false;
            if (ended != recheckingPc) { refresh(); return; }
            peers = discovered.peers();
            notice = discovered.notice();
            if (ended != null && (PhoneComputers.readyAfterEnd(ended, peers) ||
                    notice.isEmpty() && peers.stream().noneMatch(peer -> peer.fingerprint().equals(ended.fingerprint()))))
                recheckingPc = null;
            var current = session;
            if (current != null) current.refreshLan(peers);
            if (current != null && !busy && !paused && connectionStatus == R.string.reconnecting
                    && PhoneComputers.invitationReplaced(current.peer(), peers)) {
                clearSession(current);
            } else if (page == 0) render();
        }, error -> {
            if (target != client) return;
            refreshing = false;
            if (ended != recheckingPc) { refresh(); return; }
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

    private void connectOptions(SupportClient.Peer peer, boolean online) {
        if (session != null || busy) return;
        if (identity.relay() != null) {
            if (online) pair(peer, "");
            else {
                var menu = ui.sheet(peer.name());
                menu.content.addView(ui.text(getString(R.string.offline), 15, MUTED, false));
                menu.add("Devices", R.string.connect, () -> pair(peer, "", true));
                menu.add("Network", R.string.wan_address, () -> wanAddress(peer));
                menu.show();
            }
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
        var ended = recheckingPc != null && recheckingPc.fingerprint().equals(peer.fingerprint()) ? recheckingPc : null;
        connectionStatus = R.string.connecting;
        var dialog = new AlertDialog.Builder(this).setTitle(peer.name()).setMessage(R.string.connecting).setCancelable(false).show();
        async(() -> {
            var route = peer;
            if (rediscover || ended != null) {
                var discovered = PhoneComputers.discoverAfterEnd(ended, current::discover).peers();
                if (ended != null && !PhoneComputers.readyAfterEnd(ended, discovered))
                    throw new UiError.Io(R.string.no_connection_route);
                for (var candidate : discovered) {
                    if (!candidate.fingerprint().equals(peer.fingerprint())) continue;
                    route = knownAddress(PhoneComputers.withSavedWan(candidate, peer));
                    break;
                }
            }
            var connected = PhoneComputers.pair(route, code, current::discover,
                    target -> current.pair(target, code, this::knownAddress));
            try { access.saveSession(identity, connected); }
            catch (Exception storageError) {
                try { connected.call("session.end", Wire.json()); } catch (Exception ignored) {}
                throw storageError;
            }
            return connected;
        }, connected -> {
            dialog.dismiss();
            busy = false;
            if (identity.relay() == null) hideOnLan(connected.peer().fingerprint(), false);
            useSession(connected);
            select(1);
        }, error -> {
            dialog.dismiss();
            busy = false;
            if (error instanceof DeviceAccess.Denied denied && denied.own) { unpaired(); return; }
            showError(getString(R.string.connection_failed), error);
        });
    }

    private void useSession(SupportClient.Session connected) {
        pairing.close();
        session = connected;
        controlRoute = connected.controlRoute();
        screenLock = new ScreenLock(preferences, connected.peer().fingerprint());
        canLockScreen = false;
        inputAllowed = true;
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

    private void unpaired() {
        if (identity == null || access.enrolled() && identity.expires() > Instant.now().getEpochSecond()) return;
        identity = null;
        client = null;
        access.clearHistory();
        pairing.close();
        loadingAccess = false;
        peers = List.of();
        refreshing = receivingPage = false;
        page = 0;
        if (session != null) clearSession(session);
        PhoneReceiveService.stop(this);
        render();
    }

    private void checkAccess(SupportClient.Session current, long now) {
        var profile = identity;
        if (loadingAccess || profile == null || profile.relay() == null || pairing.renewing() || accessPending || now < nextAccessCheck) return;
        if (profile.expires() <= Instant.now().getEpochSecond()) { unpaired(); return; }
        accessPending = true;
        nextAccessCheck = now + DeviceAccess.INTERVAL_MS;
        boolean resuming = current != null && !current.permitted();
        async(() -> {
            if (current == null) {
                try { access.requireAccess(profile, profile.canControl(), null); }
                catch (DeviceAccess.Denied denied) {
                    if (denied.own || !profile.canControl()) throw denied;
                    // Replacement revokes control without removing the phone as a receiver.
                    access.requireAccess(profile, false, null);
                    return false;
                }
            }
            else current.confirmAccess();
            return true;
        }, allowed -> {
            accessPending = false;
            if (!allowed && profile == identity && session == null && !pairing.renewing() && !loadingAccess) {
                access.clearSession();
                access.clearHistory();
                activate(new PhoneAccess.Identity(null, null, null, profile.relay(), List.of(),
                        profile.expires(), profile.relayBinding()), false);
                toast(getString(R.string.controller_not_approved));
            }
            if (resuming && session == current && foreground) {
                lastSessionContact = SystemClock.elapsedRealtime();
                main.removeCallbacks(pulse);
                main.post(pulse);
            }
        }, error -> {
            accessPending = false;
            if (identity != profile || !(error instanceof DeviceAccess.Denied denied)) return;
            if (denied.own) unpaired();
            else if (current != null && current == session) {
                clearSession(current);
                pullRoster();
                toast(message(error));
            }
        });
    }

    private void pulse() {
        if (!foreground || isDestroyed()) return;
        long now = SystemClock.elapsedRealtime();
        var current = session;
        checkAccess(current, now);
        if (current != null && !current.permitted()) {
            if (viewerTask != null) stopViewer();
            if (!paused) setStatus(R.string.reconnecting);
            main.postDelayed(pulse, 5000);
            return;
        }
        // A PC restart can drop a direct connection without ever producing a relay 404.
        boolean recheck = current != null && !phoneTarget() && !paused && connectionStatus == R.string.reconnecting
                && !current.peer().invitation().isEmpty();
        if (client != null && !busy && !refreshing && devicesRefreshDue(showingDevices(), recheck, lastDevicesRefresh, now))
            refresh();
        else if (now - lastRosterRefresh >= ROSTER_REFRESH_INTERVAL_MS) pullRoster();
        if (phoneTarget() && !paused && !busy && now - lastSessionContact >= PhoneReceiver.IDLE_MS) {
            finishRemoteSession(current);
        } else if (current != null && !heartbeatPending && !paused && !busy) {
            int epoch = heartbeatEpoch;
            heartbeatPending = true;
            async(() -> Wire.object(current.heartbeat.call("session.heartbeat", Wire.json())), data -> {
                if (epoch != heartbeatEpoch) return;
                heartbeatPending = false;
                if (session != current || !foreground || paused || busy) return;
                lastSessionContact = SystemClock.elapsedRealtime();
                pcName = data.optString("machine", current.peer().name());
                canLockScreen = data.optBoolean("canLockScreen");
                boolean allowed = data.optBoolean("inputAllowed", true);
                if (allowed != inputAllowed) {
                    inputAllowed = allowed;
                    if (page == 1) { hideKeyboard(); stopViewer(); render(); }
                }
                setStatus(R.string.connected);
                if (current.heartbeatSwitchPending()) {
                    main.removeCallbacks(pulse);
                    main.post(pulse);
                }
                if (page == 1) {
                    if (viewerTask == null) startViewer();
                    else viewerTask.retryDirect();
                }
            }, error -> {
                if (epoch != heartbeatEpoch) return;
                heartbeatPending = false;
                if (shuttingDown(error)) { finishShutdown(current); return; }
                if (session != current || !foreground || paused || busy) return;
                if (phoneTarget() && phoneSessionEnded(error)) finishRemoteSession(current);
                else if (error instanceof SupportClient.Rejected r && ("access_denied".equals(r.code) || "mobile_unavailable".equals(r.code))) {
                    finishLeave(current, true);
                    toast(message(error));
                } else {
                    // A relay 404 can also mean the PC is briefly offline. Check for a new invitation.
                    boolean check = error instanceof DesktopTransport.MissingInvitation &&
                            (connectionStatus != R.string.reconnecting || now - lastDevicesRefresh >= RECONNECT_REFRESH_INTERVAL_MS);
                    setStatus(R.string.reconnecting);
                    if (check) refresh();
                }
            });
        }
        main.postDelayed(pulse, 5000);
    }

    static boolean devicesRefreshDue(boolean showingDevices, boolean recheckingSession, long lastRefresh, long now) {
        long interval = recheckingSession ? RECONNECT_REFRESH_INTERVAL_MS : DEVICE_REFRESH_INTERVAL_MS;
        return (showingDevices || recheckingSession) && now - lastRefresh >= interval;
    }

    private void setStatus(int status) {
        var route = status == R.string.connected ? session.controlRoute() : null;
        if (status == connectionStatus && route == controlRoute && (screenName == null || pcName.equals(screenName.getText().toString()))) return;
        controlRoute = route;
        connectionStatus = status;
        if (page == 1 && status != R.string.connected) { hideKeyboard(); resetInputQueue(); }
        if (page == 0) render();
        else if (session != null) updateStrip();
    }

    static int routeLabel(int status, ConnectionRoute screen, ConnectionRoute control, boolean changed) {
        if (status != R.string.connected) return status;
        var route = screen != null ? screen : control;
        if (route == null) return R.string.connecting;
        return switch (route) {
            case LAN -> R.string.connected_lan;
            case WAN -> changed && screen != null ? R.string.relay_to_wan : R.string.connected_wan;
            case RELAY -> R.string.connected_relay;
        };
    }

    private void setScreenRoute(ConnectionRoute route) {
        if (screenRoute == route) return;
        main.removeCallbacks(finishRouteChange);
        var previous = screenRoute != null ? screenRoute : controlRoute;
        boolean backOnLan = previous == ConnectionRoute.WAN && route == ConnectionRoute.LAN;
        if (backOnLan || previous == ConnectionRoute.RELAY && (route == ConnectionRoute.WAN || route == ConnectionRoute.LAN)) {
            if (session != null) session.preferDirect(route);
            if (route == ConnectionRoute.WAN) main.postDelayed(finishRouteChange, 3000);
            if (!heartbeatPending) {
                main.removeCallbacks(pulse);
                main.post(pulse);
            }
        }
        screenRoute = route;
        if (android.os.Build.VERSION.SDK_INT >= 35 && desktop != null)
            desktop.setRequestedFrameRate(route == ConnectionRoute.WAN && remoteInput && inputAllowed
                    ? View.REQUESTED_FRAME_RATE_CATEGORY_HIGH : View.REQUESTED_FRAME_RATE_CATEGORY_DEFAULT);
        if ((route == ConnectionRoute.WAN || backOnLan) && !phoneTarget())
            queueInput(false, (target, epoch) -> target.input.prepareInput());
        if (route == ConnectionRoute.WAN && !phoneTarget()) {
            interactiveUntil = SystemClock.elapsedRealtime();
            main.removeCallbacks(interactivePulse);
            main.postDelayed(interactivePulse, 250);
        }
        updateStrip();
        if (route == ConnectionRoute.RELAY && viewerTask != null) viewerTask.retryDirect();
    }

    private void updateStrip() {
        int status = page == 1 ? video.status(connectionStatus, SystemClock.elapsedRealtime()) : connectionStatus;
        if (page == 1 && screenHint != null) {
            boolean live = status == R.string.connected;
            desktop.control(live && remoteInput && inputAllowed);
            screenHint.setVisibility(live ? View.GONE : View.VISIBLE);
            if (!live) screenHint.setText(status == R.string.video_interrupted ? R.string.video_retry : status);
        }
        if (screenName == null) return;
        var screen = page == 1 ? screenRoute : null;
        boolean connected = status == R.string.connected && (screen != null || controlRoute != null);
        screenName.setText(pcName);
        screenStatus.setText(routeLabel(status, screen, controlRoute, main.hasCallbacks(finishRouteChange)));
        screenStatus.setTextColor(connected ? GREEN : MUTED);
        statusDot.setBackground(ui.shape(connected ? GREEN : MUTED, 0, 12));
    }

    private void endSupport() {
        stopChatGpt();
        var current = session;
        if (current == null || busy) return;
        boolean lock = screenLock.enabled();
        ui.sheet(getString(R.string.end_support_title, pcName)).confirm(
                lock ? R.string.lock_end_prompt : R.string.end_support_prompt, R.string.end_support,
                () -> { if (current == session) leaveSession(true, lock); });
    }

    private void updatePauseAction() {
        if (pauseAction == null || screenLock == null) return;
        boolean lock = screenLock.enabled();
        pauseAction.removeAllViews();
        pauseAction.addView(ui.iconButton(lock ? "Pause lock" : "Pause",
                getString(lock ? R.string.pause_lock : R.string.pause_session), () -> {
            stopChatGpt();
            var current = session;
            if (current == null || busy) return;
            if (!screenLock.enabled()) { leaveSession(false, false); return; }
            ui.sheet(getString(R.string.pause_lock_title, pcName)).confirm(R.string.pause_lock_prompt, R.string.pause_lock,
                    () -> { if (session == current) leaveSession(false, true); });
        }), new FrameLayout.LayoutParams(FILL, FILL));
    }

    private void leaveSession(boolean end, boolean lock) {
        var current = session;
        if (current == null || busy) return;
        busy = true;
        hideKeyboard();
        stopViewer();
        boolean supported = canLockScreen;
        async(() -> {
            current.leave(end, lock, supported);
            return true;
        }, ignored -> {
            busy = false;
            if (session != current) return;
            finishLeave(current, end);
        }, error -> {
            busy = false;
            if (session != current) return;
            if (shuttingDown(error)) { finishShutdown(current); return; }
            if (phoneSessionEnded(error)) {
                finishLeave(current, true);
                if (lock) showError(getString(R.string.lock_failed), error);
                return;
            }
            if (error instanceof IOException && !(error instanceof SupportClient.Rejected) && !lock) {
                finishLeave(current, end);
                showError(getString(end ? R.string.ended_locally : R.string.paused_locally),
                        new UiError.Io(R.string.disconnect_unconfirmed, message(error)));
                return;
            }
            startViewer();
            if (!lock) showError(getString(end ? R.string.end_support_failed : R.string.disconnect_failed), error);
            else new AlertDialog.Builder(this).setTitle(R.string.lock_failed).setMessage(message(error))
                    .setNegativeButton(R.string.cancel, null)
                    .setPositiveButton(R.string.leave_unlocked, (d, n) -> {
                        if (current == session) leaveSession(end, false);
                    }).show();
        });
    }

    private void finishLeave(SupportClient.Session current, boolean end) {
        if (end) {
            recheckingPc = phoneTarget() ? null : current.peer();
            clearSession(current);
            refresh();
        } else {
            paused = true;
            preferences.edit().putBoolean("paused", true).apply();
            setStatus(R.string.disconnected_reconnect);
            select(0);
        }
    }

    private void lockNow(SupportClient.Session current) {
        if (current != session || busy || paused) return;
        busy = true;
        hideKeyboard();
        resetInputQueue();
        boolean supported = canLockScreen;
        async(() -> {
            ScreenLock.send(current::call, "screen.lock", true, supported);
            return true;
        }, ignored -> {
            busy = false;
            if (session == current) toast(getString(R.string.lock_sent, pcName));
        }, error -> {
            busy = false;
            if (shuttingDown(error)) finishShutdown(current);
            else if (session == current) showError(getString(R.string.lock_failed), error);
        });
    }

    private void clearSession(SupportClient.Session current) {
        if (session != current) return;
        current.suspendAccess();
        hideKeyboard();
        keyboard = null;
        setFullScreen(false);
        page = 0;
        session = null;
        screenLock = null;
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

    private static boolean shuttingDown(Exception error) {
        return error instanceof SupportClient.Rejected refusal && PhoneReceiver.SHUTTING_DOWN.equals(refusal.code);
    }

    private void finishShutdown(SupportClient.Session current) {
        if (session != current) return;
        toast(getString(R.string.device_shutting_down, pcName));
        recheckingPc = null;
        finishRemoteSession(current);
    }

    private void finishRemoteSession(SupportClient.Session current) {
        if (session != current) return;
        var available = new ArrayList<>(peers);
        available.removeIf(peer -> peer.fingerprint().equals(current.peer().fingerprint()));
        peers = available;
        clearSession(current);
        main.postDelayed(() -> {
            if (foreground && page == 0 && session == null) refresh();
        }, PhoneReceiver.CLOSE_GRACE_MS);
    }

    private void sessionHeader(LinearLayout layout) {
        var header = ui.row();
        header.setBackgroundColor(BAR);
        header.setPadding(ui.dp(4), ui.dp(4), ui.dp(8), ui.dp(4));
        header.setMinimumHeight(ui.dp(64));
        header.addView(ui.iconButton("Back", getString(R.string.back), this::onBackPressed), new LinearLayout.LayoutParams(ui.dp(48), ui.dp(48)));
        var info = ui.column();
        info.setPadding(ui.dp(10), 0, ui.dp(4), 0);
        screenName = ui.text("", 19, TEXT, true);
        screenName.setSingleLine();
        screenName.setEllipsize(android.text.TextUtils.TruncateAt.END);
        info.addView(screenName);
        ui.space(info, 3);
        var state = ui.row();
        statusDot = ui.text("", 1, TEXT, false);
        state.addView(statusDot, new LinearLayout.LayoutParams(ui.dp(9), ui.dp(9)));
        screenStatus = ui.text("", 15, GREEN, false);
        screenStatus.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        var status = new LinearLayout.LayoutParams(WRAP, WRAP); status.leftMargin = ui.dp(9);
        state.addView(screenStatus, status);
        info.addView(state);
        updateStrip();
        header.addView(info, new LinearLayout.LayoutParams(0, WRAP, 1));
        if (page == 1) header.addView(ui.iconButton("Fullscreen", getString(R.string.full_screen), this::toggleFullScreen),
                new LinearLayout.LayoutParams(ui.dp(48), ui.dp(48)));
        pauseAction = new FrameLayout(this);
        updatePauseAction();
        header.addView(pauseAction, new LinearLayout.LayoutParams(ui.dp(48), ui.dp(48)));
        header.addView(ui.link(R.string.end_short, RED, this::endSupport));
        layout.addView(header);
    }

    private void screen(LinearLayout layout) {
        var picture = new FrameLayout(this);
        desktop = new DesktopView(this, this::sendPointerInput, this::noteInteraction);
        desktop.restore(viewport);
        desktop.control(false);
        desktop.touchTarget(phoneTarget());
        picture.addView(desktop, new FrameLayout.LayoutParams(FILL, FILL));
        keyboard = new RemoteKeyboard(this, this::sendTypingInput);
        picture.addView(keyboard, new FrameLayout.LayoutParams(1, 1));
        screenHint = ui.text(getString(R.string.waiting_for_screen), 16, MUTED, false);
        screenHint.setGravity(Gravity.CENTER);
        screenHint.setBackgroundColor(0xc0101318);
        screenHint.setClickable(true);
        screenHint.setPadding(ui.dp(20), 0, ui.dp(20), 0);
        picture.addView(screenHint, new FrameLayout.LayoutParams(FILL, FILL, Gravity.CENTER));
        updateStrip();
        viewerArea = new LinearLayout(this) {
            @Override protected void onMeasure(int width, int height) {
                if (chatPanel != null && viewerArea == this)
                    sizeChat(MeasureSpec.getSize(width), MeasureSpec.getSize(height));
                super.onMeasure(width, height);
            }
        };
        viewerArea.setOrientation(LinearLayout.VERTICAL);
        layout.addView(viewerArea, new LinearLayout.LayoutParams(FILL, 0, 1));
        viewerArea.addView(picture, new LinearLayout.LayoutParams(FILL, 0, 1));
        if (fullScreen) {
            if (phoneTarget() && remoteInput && inputAllowed) viewerArea.addView(ui.phoneNavigation(this::sendPhoneSystemAction, this::toggleFullScreen),
                    new LinearLayout.LayoutParams(FILL, ui.dp(48)));
            else {
                var exit = ui.iconButton("Collapse", getString(R.string.exit_full_screen), this::toggleFullScreen);
                exit.setBackground(ui.shape(0xb0101318, 0, 12));
                picture.addView(exit, new FrameLayout.LayoutParams(ui.dp(48), ui.dp(48), Gravity.TOP | Gravity.END));
            }
        } else {
            var bar = ui.row();
            bar.setBackgroundColor(BAR);
            if (phoneTarget() && remoteInput && inputAllowed) {
                tool(bar, "Back chevron", R.string.back, () -> sendPhoneSystemAction("back"));
                tool(bar, "Home", R.string.home, () -> sendPhoneSystemAction("home"));
                tool(bar, "Tasks", R.string.tasks, () -> sendPhoneSystemAction("overview"));
                tool(bar, "Keyboard", R.string.keyboard, this::keyboard);
            } else if (!phoneTarget()) {
                if (remoteInput && inputAllowed) {
                    tool(bar, "Keyboard", R.string.keyboard, this::keyboard);
                    tool(bar, "Clipboard", R.string.paste, this::sendClipboard);
                }
                tool(bar, "Fit", R.string.fit, desktop::fit);
                tool(bar, "Files", R.string.files, () -> select(2));
                tool(bar, "Tools", R.string.tools, () -> select(3));
            }
            tool(bar, "Options", R.string.more, this::screenOptions);
            viewerTools = bar;
            viewerArea.addView(bar, new LinearLayout.LayoutParams(FILL, ui.dp(68)));
        }
        startViewer();
    }

    private void tool(LinearLayout bar, String icon, int label, Runnable action) {
        bar.addView(ui.toolbar(icon, getString(label), action), new LinearLayout.LayoutParams(0, FILL, 1));
    }

    private void startViewer() {
        var target = session;
        if (!foreground || page != 1 || target == null || !target.permitted() || viewerTask != null || busy || paused) return;
        var task = new SupportClient.Task();
        viewerTask = task;
        int selected = monitor;
        boolean limited = economy;
        screenIo.execute(() -> {
            try {
                var decoder = new JpegRegions();
                target.stream(task, selected, limited, (packet, geometry, route) -> decodePreview(task, decoder, packet, geometry, route));
            } catch (Exception error) {
                if (shuttingDown(error) || phoneSessionEnded(error)) main.post(() -> {
                    if (viewerTask != task) return;
                    if (shuttingDown(error)) finishShutdown(target);
                    else if (phoneTarget()) finishRemoteSession(target);
                });
            } finally {
                task.cancelled = true;
                main.post(() -> { if (viewerTask == task) interruptVideo(); });
            }
        });
    }

    private void interruptVideo() {
        hideKeyboard();
        stopViewer();
        video.reset(true);
        updateStrip();
        main.postDelayed(this::startViewer, 1200);
    }

    private boolean liveVideo() {
        var task = viewerTask;
        return task != null && !task.cancelled && video.live(SystemClock.elapsedRealtime());
    }

    private void checkVideo() {
        long remaining = video.remaining(SystemClock.elapsedRealtime());
        if (remaining <= 0) { interruptVideo(); return; }
        // Older LAN and relay senders suppress identical frames without idle notices.
        long next = remaining - 4000;
        if (next <= 0 && !phoneTarget() && screenRoute != ConnectionRoute.WAN) {
            var target = session;
            async(() -> target.call("screen.refresh", Wire.json()), ignored -> {}, ignored -> {});
        }
        main.postDelayed(videoCheck, next > 0 ? next : remaining);
    }

    private boolean decodePreview(SupportClient.Task task, JpegRegions decoder, Wire.Packet packet,
                                  SupportClient.Geometry geometry, ConnectionRoute route) throws IOException {
        if (viewerTask != task || task.cancelled) return false;
        if (packet.kind() == 3) {
            main.post(() -> {
                if (viewerTask == task && screenRoute == route) video.idle(SystemClock.elapsedRealtime());
            });
            return true;
        }
        byte[] jpeg = packet.payload();
        if (LatencyTrace.enabled) LatencyTrace.mark("decodeStart", System.identityHashCode(jpeg), 0);
        Bitmap bitmap = route == ConnectionRoute.WAN ? decoder.decode(packet, geometry.layout())
                : BitmapFactory.decodeByteArray(jpeg, 0, jpeg.length);
        if (bitmap == null) throw new UiError.Io(R.string.unsupported_screen_format);
        if (LatencyTrace.enabled) LatencyTrace.mark("decode", System.identityHashCode(jpeg), System.identityHashCode(bitmap));
        if (viewerTask != task || task.cancelled) { bitmap.recycle(); return false; }
        if (route == ConnectionRoute.WAN) bitmap.prepareToDraw();
        Preview prior = pending.getAndSet(new Preview(task, bitmap, geometry, route));
        if (prior != null) prior.bitmap().recycle();
        if (presentQueued.compareAndSet(false, true)) main.post(this::showPreview);
        return true;
    }

    private void showPreview() {
        presentQueued.set(false);
        Preview frame = pending.getAndSet(null);
        if (frame == null) return;
        if (frame.task() != viewerTask || frame.task().cancelled || desktop == null) { frame.bitmap().recycle(); return; }
        lastSessionContact = SystemClock.elapsedRealtime();
        desktop.setFrame(frame.bitmap(), frame.layout());
        video.frame(lastSessionContact);
        if (chatTask != null) chatTask.displayChanged(frame.layout());
        if (screenRoute == null) main.postDelayed(videoCheck, ViewerVideo.TIMEOUT_MS - 4000);
        setScreenRoute(frame.route());
    }

    private void stopViewer() {
        var old = viewerTask;
        viewerTask = null;
        main.removeCallbacks(videoCheck);
        video.reset(false);
        setScreenRoute(null);
        if (old != null) io.execute(old::close);
        var current = session;
        if (current != null) io.execute(current.input::close);
        resetInputQueue();
        Preview last = pending.getAndSet(null);
        if (last != null) last.bitmap().recycle();
    }

    private void resetInputQueue() {
        stopChatGpt();
        main.removeCallbacks(interactivePulse);
        interactiveUntil = 0;
        pulseNotBefore = 0;
        inputEpoch++;
        inputIo.getQueue().clear();
        if (keyboard != null) keyboard.resetContext();
    }

    private void noteInteraction() {
        if (screenRoute != ConnectionRoute.WAN || phoneTarget() || !remoteInput || !inputAllowed) return;
        long now = SystemClock.elapsedRealtime();
        if (now >= interactiveUntil) {
            main.removeCallbacks(interactivePulse);
            main.post(interactivePulse);
        }
        interactiveUntil = now + 2000;
    }

    private void sendInput(JSONObject input) {
        stopChatGpt();
        noteInteraction();
        queueInput("move".equals(input.optString("kind")), (target, epoch) -> {
            LatencyTrace.mark("input", -1, 0);
            target.input.call("ui.input", input);
        });
    }

    // Keep a fresh WAN connection warm through a short reading pause, then stop entirely.
    static int pulseInterval(long sinceBurst) {
        return sinceBurst >= 30_000 ? 0 : sinceBurst < 0 ? INTERACTIVE_PULSE_MS : 250;
    }

    static long pulseBackoffUntil(long started, long finished) {
        return finished - started >= 200 ? finished + 3000 : 0;
    }

    private void interactivePulse() {
        var target = session;
        int interval = pulseInterval(SystemClock.elapsedRealtime() - interactiveUntil);
        if (target == null || !foreground || busy || paused || page != 1 || screenRoute != ConnectionRoute.WAN ||
                !remoteInput || !inputAllowed || interactiveUntil == 0 || interval == 0) return;
        if (SystemClock.uptimeMillis() < pulseNotBefore) {
            main.postAtTime(interactivePulse, pulseNotBefore);
            return;
        }
        if (interactivePending || heartbeatPending) {
            main.postDelayed(interactivePulse, interval);
            return;
        }
        interactivePending = true;
        int epoch = inputEpoch;
        long earliestNext = SystemClock.uptimeMillis() + interval;
        io.execute(() -> {
            long started = SystemClock.uptimeMillis();
            try { target.heartbeat.pulseDirect(); }
            catch (SupportClient.Rejected error) {
                if (shuttingDown(error)) main.post(() -> { if (epoch == inputEpoch) finishShutdown(target); });
            }
            finally {
                long resume = pulseBackoffUntil(started, SystemClock.uptimeMillis());
                main.post(() -> {
                    interactivePending = false;
                    if (session != target || epoch != inputEpoch || interactiveUntil == 0) return;
                    main.removeCallbacks(interactivePulse);
                    pulseNotBefore = resume;
                    main.postAtTime(interactivePulse, Math.max(resume, interval > INTERACTIVE_PULSE_MS &&
                            SystemClock.elapsedRealtime() < interactiveUntil ? 0 : earliestNext));
                });
            }
        });
    }

    private void queueInput(boolean move, InputAction action) {
        var target = session;
        if (target == null || !remoteInput || !inputAllowed || !foreground || page != 1 || busy || paused ||
                connectionStatus != R.string.connected || !liveVideo()) return;
        int epoch = inputEpoch;
        Runnable send = () -> {
            if (target != session || epoch != inputEpoch || !liveVideo()) return;
            try {
                action.send(target, epoch);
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
            inputIo.execute(move ? new InputQueue.Move(send, target, epoch) : send);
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

    void stopChatGpt() {
        if (chatTask != null) chatTask.stop();
    }

    private void openChatGpt() {
        if (chatPanel != null || session == null || viewerTools == null || busy || paused) return;
        hideKeyboard();
        desktop.chatOpen(true);
        viewerTools.setVisibility(View.GONE);
        chatPanel = new ChatGptPanel(this, ui, chatAccount, remoteInput && inputAllowed);
        viewerArea.addView(chatPanel);
        chatPanel.accountChanged(chatAuth.signedIn(), chatAccount.pending());
    }

    private void sizeChat(int width, int height) {
        boolean side = !chatPanel.promptOnly() && width >= ui.dp(600) && width > height;
        viewerArea.setOrientation(side ? LinearLayout.HORIZONTAL : LinearLayout.VERTICAL);
        var image = viewerArea.getChildAt(0).getLayoutParams();
        image.width = side ? 0 : FILL;
        image.height = side ? FILL : 0;
        var panel = chatPanel.getLayoutParams();
        panel.width = side ? Math.min(ui.dp(412), width / 2) : FILL;
        panel.height = side ? FILL : WRAP;
    }

    private void closeChatGpt() {
        if (chatPanel == null) return;
        stopChatGpt();
        chatPanel.hideIme();
        viewerArea.removeView(chatPanel);
        chatPanel = null;
        viewerArea.setOrientation(LinearLayout.VERTICAL);
        viewerArea.getChildAt(0).setLayoutParams(new LinearLayout.LayoutParams(FILL, 0, 1));
        viewerTools.setVisibility(View.VISIBLE);
        desktop.chatOpen(false);
    }

    void askChatGpt(String prompt, ChatGptTask.Mode mode, JSONArray history, ChatGptTask.Listener listener) {
        stopChatGpt();
        chatTask = new ChatGptTask(io, new ChatGptResponses(chatAuth), chatRemote(mode != ChatGptTask.Mode.VIEW),
                new ChatGptTask.Listener() {
                    public void step(String text, ChatGptAction action, Runnable approve) {
                        if (desktop != null) desktop.proposal(approve == null ? null : action);
                        listener.step(text, action, approve);
                    }
                    public void retrying() { step(getString(R.string.chatgpt_retrying), null, null); }
                    public void finish(String answer, int error) {
                        chatTask = null;
                        if (desktop != null) desktop.proposal(null);
                        listener.finish(answer, error);
                    }
                }, phoneTarget(), mode, history);
        chatTask.start(prompt);
    }

    private ChatGptTask.Remote chatRemote(boolean control) {
        var target = session;
        var viewer = viewerTask;
        int epoch = inputEpoch;
        return new ChatGptTask.Remote() {
            private boolean current() {
                return target != null && target == session && epoch == inputEpoch && viewer == viewerTask &&
                        target.permitted() && liveVideo();
            }

            @Override public ChatGptTask.Frame frame() {
                if (!current() || !foreground || busy || paused || page != 1 || desktop == null ||
                        connectionStatus != R.string.connected || control && (!remoteInput || !inputAllowed)) return null;
                return desktop.remoteFrame(video.lastUpdate());
            }

            @Override public void send(JSONObject input, BooleanSupplier permitted, Consumer<Boolean> result) {
                if (!control || frame() == null || !permitted.getAsBoolean()) { result.accept(false); return; }
                noteInteraction();
                queueInput(false, (device, generation) -> {
                    boolean applied;
                    try { applied = device.input.applyInput(input, () -> current() && permitted.getAsBoolean()); }
                    catch (Exception uncertain) { applied = false; }
                    boolean accepted = applied;
                    main.post(() -> result.accept(accepted && frame() != null));
                });
            }
        };
    }

    private void sendTypingInput(JSONObject input) {
        if (desktop != null) desktop.revealTypingTarget();
        sendInput(input);
    }

    private void keyboard() {
        if (session == null || !remoteInput || !inputAllowed || paused || busy || !liveVideo() || connectionStatus != R.string.connected) {
            toast(getString(R.string.keyboard_needs_input)); return;
        }
        if (keyboard.getVisibility() == View.VISIBLE) { hideKeyboard(); return; }
        desktop.keyboardVisible(true);
        keyboard.show();
    }

    private void hideKeyboard() {
        if (desktop != null) desktop.keyboardVisible(false);
        if (keyboard != null && keyboard.getVisibility() == View.VISIBLE) keyboard.hide();
    }

    private void screenOptions() {
        if (session == null || busy) return;
        var menu = ui.sheet(getString(R.string.session_controls));
        var target = session;
        var preference = screenLock;
        menu.add("ChatGPT", R.string.chatgpt, BLUE, () -> { if (session == target) openChatGpt(); });
        ui.divider(menu.content);
        if (canLockScreen) {
            menu.add("Lock", R.string.lock_now, BLUE, () -> lockNow(target));
            if (phoneTarget()) menu.content.addView(ui.text(getString(R.string.lock_phone_hint), 14, MUTED, false));
        } else {
            menu.content.addView(ui.option("Lock", getString(R.string.lock_now), getString(R.string.lock_unavailable), MUTED, null, null));
        }
        if (canLockScreen || preference.enabled())
            menu.content.addView(ui.toggle("Shield", R.string.lock_on_disconnect, getString(R.string.lock_when),
                    preference.enabled(), on -> { preference.setEnabled(on); updatePauseAction(); }));
        ui.space(menu.content, 6);
        ui.divider(menu.content);
        ui.space(menu.content, 6);
        menu.add("Screen", R.string.display_menu, this::displayOptions);
        if (inputAllowed) menu.add("Keyboard", R.string.input_menu, this::inputOptions);
        if (!phoneTarget()) menu.add("Clipboard", R.string.copy_remote_clipboard, this::readClipboard);
        menu.add("Camera", R.string.save_screenshot, this::screenshot);
        menu.show();
    }

    private void displayOptions() {
        var menu = ui.sheet(getString(R.string.display_menu));
        if (!phoneTarget()) menu.add("Screen", R.string.choose_monitor, this::monitors);
        menu.add("Refresh", R.string.refresh_screen, () -> rpc("screen.refresh", Wire.json(), ignored -> {}));
        menu.show();
    }

    private void inputOptions() {
        var menu = ui.sheet(getString(R.string.input_menu));
        menu.add("Keyboard", remoteInput ? R.string.view_only : R.string.enable_input, () -> {
            remoteInput = !remoteInput;
            if (!remoteInput) hideKeyboard();
            stopViewer();
            render();
        });
        if (remoteInput && phoneTarget()) {
            menu.add(null, R.string.notifications, () -> sendPhoneSystemAction("notifications"));
            menu.add(null, R.string.quick_settings, () -> sendPhoneSystemAction("quick_settings"));
        } else if (remoteInput) {
            menu.add(null, R.string.keyboard_shortcuts, this::shortcuts);
            menu.add(null, R.string.scroll_up, () -> desktop.scroll(480));
            menu.add(null, R.string.scroll_down, () -> desktop.scroll(-480));
        }
        menu.show();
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
            sendInput(RemoteTextEdits.shortcut(virtualKeys[choice]));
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
        if (session == null || !remoteInput || !inputAllowed || paused || busy || !liveVideo() || connectionStatus != R.string.connected) {
            toast(getString(R.string.keyboard_needs_input)); return;
        }
        var clip = getSystemService(ClipboardManager.class).getPrimaryClip();
        CharSequence value = clip == null || clip.getItemCount() == 0 ? null : clip.getItemAt(0).getText();
        if (value == null || value.length() == 0) { toast(getString(R.string.phone_clipboard_empty)); return; }
        String text = value.toString();
        if (text.length() > 512 * 1024) { toast(getString(R.string.clipboard_too_large)); return; }
        if (keyboard != null) keyboard.resetContext();
        long version = ++clipboardVersion;
        // Keep the write and Ctrl+V together so the next tap cannot change focus between them.
        queueInput(false, (target, epoch) -> {
            var clipboard = clipboardId(target);
            if (session != target || epoch != inputEpoch || !liveVideo()) return;
            var written = target.call("clipboard.write", Wire.json("session", clipboard, "version", version, "text", text));
            if (session != target || epoch != inputEpoch || !liveVideo()) return;
            var pasted = Wire.object(target.input.call("ui.input", RemoteTextEdits.pasteAfterWrite(written)));
            if (!pasted.optBoolean("applied")) throw new UiError.Io(R.string.operation_failed);
            main.post(() -> { if (session == target && epoch == inputEpoch) toast(getString(R.string.sent_to, pcName)); });
        });
    }

    void settings() {
        var dialog = new Dialog(this, android.R.style.Theme_Material_NoActionBar);
        var settingsPage = ui.column();
        settingsPage.setBackgroundColor(BACK);
        settingsPage.setOnApplyWindowInsetsListener((v, insets) -> {
            var bars = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
            v.setPadding(bars.left, bars.top, bars.right, bars.bottom);
            return WindowInsets.CONSUMED;
        });
        settingsPage.addView(ui.pageHeader(getString(R.string.settings), dialog::dismiss));
        var layout = ui.content(settingsPage);
        String status = getString(R.string.pair_phone_required);
        if (identity != null) {
            var date = DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM)
                    .withLocale(getResources().getConfiguration().getLocales().get(0)).withZone(ZoneId.systemDefault());
            status = getString(identity.canControl() ? R.string.phone_authorized_until : R.string.receive_only_until,
                    date.format(Instant.ofEpochSecond(identity.expires())));
        }
        layout.addView(ui.text(status, 15, MUTED, false));
        ui.space(layout, 16);
        if (identity != null) ui.item(layout, "Refresh", getString(R.string.pair_again), null, () -> {
            var state = PhoneReceiveService.state();
            if (session != null || busy || capturePrompt || state.sharing() || state.pendingCapture()) {
                toast(getString(R.string.end_before_changing_access));
                return;
            }
            dialog.dismiss();
            pairing.receive(true);
            PhoneReceiveService.stop(this);
            render();
        });
        if (client != null || chatAuth.signedIn()) ui.item(layout, "ChatGPT", getString(R.string.chatgpt),
                getString(R.string.chatgpt_account_settings), chatAccount::show);
        if (client != null) layout.addView(ui.toggle("Network", R.string.relay_economy, getString(R.string.relay_economy_hint), economy, on -> {
            economy = on;
            preferences.edit().putBoolean("economy", economy).apply();
        }));
        ui.divider(layout);
        ui.space(layout, 16);
        var updates = ui.row();
        var version = ui.column();
        version.addView(ui.text(getString(R.string.installed_version, BuildConfig.VERSION_NAME), 16, TEXT, false));
        ui.space(version, 4);
        boolean hasRelay = identity != null && identity.relay() != null;
        updateLabel = ui.text(hasRelay && updateStatus != null ? updateStatus : getString(R.string.update_setup), 14, MUTED, false);
        updateLabel.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        version.addView(updateLabel);
        updates.addView(version, new LinearLayout.LayoutParams(0, WRAP, 1));
        if (hasRelay) updates.addView(ui.iconButton("Refresh", getString(R.string.check_updates), this::checkForUpdate),
                new LinearLayout.LayoutParams(ui.dp(48), ui.dp(48)));
        layout.addView(updates);
        dialog.setOnDismissListener(ignored -> updateLabel = null);
        if (identity != null) {
            ui.space(layout, 24);
            layout.addView(ui.option("Close", getString(R.string.forget_phone_access), null, RED, null, () -> {
                if (session != null || busy) { toast(getString(R.string.end_before_removing_access)); return; }
                new AlertDialog.Builder(this).setTitle(R.string.forget_phone_access_title).setMessage(R.string.forget_phone_access_prompt)
                        .setNegativeButton(R.string.cancel, null).setPositiveButton(R.string.forget, (d, n) -> {
                            dialog.dismiss();
                            async(() -> { access.forget(); return null; }, result -> {
                                PhoneReceiveService.stop(this);
                                identity = null; client = null; peers = List.of();
                                notice = ""; refreshing = false; receivingPage = false; page = 0; render();
                            });
                        }).show();
            }));
        }
        dialog.setContentView(settingsPage);
        dialog.show();
    }

    void chooseUpload(Consumer<Uri> action) {
        uploadPicked = action;
        startActivityForResult(new Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*"), PICK_UPLOAD);
    }

    void chooseTree(Consumer<Uri> action) {
        uploadPicked = action;
        startActivityForResult(new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), PICK_UPLOAD);
    }

    void saveAs(String name, String type, Output output) {
        saveOutput = output;
        startActivityForResult(new Intent(Intent.ACTION_CREATE_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE)
                .setType(type).putExtra(Intent.EXTRA_TITLE, name), SAVE_OUTPUT);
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
            case SAVE_OUTPUT -> {
                var action = saveOutput;
                saveOutput = null;
                if (uri != null && action != null) async(() -> { action.write(uri); return null; },
                        ignored -> toast(getString(R.string.saved)));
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
        var dialog = ui.sheet(title);
        dialog.content.addView(content, new LinearLayout.LayoutParams(FILL, WRAP));
        ui.space(dialog.content, 14);
        var actions = ui.row();
        actions.setGravity(Gravity.END);
        actions.addView(ui.link(R.string.cancel, MUTED, dialog::dismiss));
        actions.addView(ui.link(action, BLUE, () -> {
            try { accepted.run(); dialog.dismiss(); }
            catch (IllegalArgumentException error) { toast(message(error)); }
        }));
        dialog.content.addView(actions);
        dialog.show();
    }

    void showError(String title, Exception error) {
        if (!isDestroyed() && !isFinishing()) new AlertDialog.Builder(this).setTitle(title).setMessage(message(error)).setPositiveButton(R.string.ok, null).show();
    }

    private String message(Exception error) {
        if (error instanceof SupportClient.Rejected r && "lock_failed".equals(r.code))
            return getString(R.string.lock_not_acknowledged);
        if (error instanceof javax.net.ssl.SSLException || error instanceof java.io.EOFException)
            return getString(R.string.connection_closed);
        return UiError.message(this, error, error instanceof SupportClient.Rejected ? R.string.request_rejected : R.string.operation_failed);
    }

    void toast(String message) { Toast.makeText(this, message, Toast.LENGTH_SHORT).show(); }
}
