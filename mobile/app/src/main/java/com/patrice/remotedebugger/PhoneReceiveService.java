package com.patrice.remotedebugger;

import android.Manifest;
import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.media.projection.MediaProjectionManager;
import android.net.ConnectivityManager;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;
import android.provider.Settings;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;

public final class PhoneReceiveService extends Service {
    static final String VIEW_SESSION = "com.patrice.remotedebugger.VIEW_PHONE_SUPPORT";
    private static final String LISTEN = "listen", START = "start-sharing", STOP = "stop-sharing", PROJECTION = "projection";
    private static final String SHARING = "phone-sharing", CONTROLLER = "phone-controller";
    private static final int SHARING_NOTIFICATION = 401, CONTROLLER_NOTIFICATION = 402, REQUEST_NOTIFICATION = 403;
    private static volatile State state = new State(false, false, false, false, "", "", "", 0);
    private static Runnable listener;
    private static PhoneReceiveService running;

    record State(boolean listening, boolean sharing, boolean pendingCapture, boolean relay, String address, String controller,
                 String error, long connectedAt) {
        boolean activelySharing() { return sharing && !controller.isEmpty(); }
    }

    private final Handler main = new Handler(Looper.getMainLooper());
    private final Runnable renewScreen = this::updateScreen;
    private PowerManager.WakeLock screen;
    private final java.util.concurrent.ExecutorService network = Executors.newSingleThreadExecutor();
    private volatile PhoneCapture capture;
    private PhoneReceiver receiver;
    private CompletableFuture<Boolean> consent;
    private boolean listening, closed;
    private String error = "";
    private long connectedAt;

    static State state() { return state; }
    static boolean canReceive(Context context) {
        return context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED;
    }
    static void listen(Runnable callback) {
        listener = callback;
        if (running != null && state.pendingCapture())
            running.getSystemService(NotificationManager.class).cancel(REQUEST_NOTIFICATION);
    }
    static void unlisten(Runnable callback) { if (listener == callback) listener = null; }
    static String deviceName(Context context) {
        String name = Settings.Global.getString(context.getContentResolver(), Settings.Global.DEVICE_NAME);
        if (name == null || name.isBlank() || name.chars().anyMatch(Character::isISOControl))
            return Build.MODEL == null || Build.MODEL.isBlank() ? context.getString(R.string.android_phone) : Build.MODEL;
        name = name.strip();
        // Pairing accepts 64 UTF-16 units. Keep the same label for discovery and display.
        if (name.length() <= 64) return name;
        return name.substring(0, Character.isHighSurrogate(name.charAt(63)) ? 63 : 64);
    }

    static void arm(Context context) {
        if (listener != null && running == null)
            context.startForegroundService(new Intent(context, PhoneReceiveService.class).setAction(LISTEN));
    }

    static void captureResult(Context context, Intent projection) {
        var host = running;
        if (host == null || host.consent == null || host.consent.isDone()) return;
        if (projection == null) { host.consent.complete(false); return; }
        context.startForegroundService(new Intent(context, PhoneReceiveService.class).setAction(START).putExtra(PROJECTION, projection));
    }

    static void stop(Context context) {
        if (running != null) running.finish();
        else context.stopService(new Intent(context, PhoneReceiveService.class));
    }

    @Override public IBinder onBind(Intent intent) { return null; }

    private final BroadcastReceiver shutdown = new BroadcastReceiver() {
        @Override public void onReceive(Context context, Intent intent) {
            // Stopping a single Android user also sends ACTION_SHUTDOWN, without the foreground flag.
            if (closed || !Intent.ACTION_SHUTDOWN.equals(intent.getAction()) ||
                    (intent.getFlags() & Intent.FLAG_RECEIVER_FOREGROUND) == 0 ||
                    intent.getBooleanExtra(Intent.EXTRA_SHUTDOWN_USERSPACE_ONLY, false)) return;
            if (receiver != null) {
                var pending = goAsync();
                receiver.shuttingDown().orTimeout(750, TimeUnit.MILLISECONDS)
                        .whenComplete((sent, error) -> pending.finish());
            }
            finish();
        }
    };

    @Override public void onCreate() {
        super.onCreate();
        registerReceiver(shutdown, new IntentFilter(Intent.ACTION_SHUTDOWN), RECEIVER_NOT_EXPORTED);
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null || STOP.equals(intent.getAction())) finish();
        else if (LISTEN.equals(intent.getAction()) && !listening) {
            if (!canReceive(this)) {
                finish();
            } else {
                try {
                    startWaiting();
                    network.execute(this::prepare);
                } catch (RuntimeException problem) { failed(problem); }
            }
        } else if (START.equals(intent.getAction())) startCapture(intent);
        return START_NOT_STICKY;
    }

    void startWaiting() {
        var notices = getSystemService(NotificationManager.class);
        notices.createNotificationChannel(new NotificationChannel(SHARING, getString(R.string.phone_screen_sharing_channel), NotificationManager.IMPORTANCE_LOW));
        notices.createNotificationChannel(new NotificationChannel(CONTROLLER, getString(R.string.remote_control_connected_channel), NotificationManager.IMPORTANCE_HIGH));
        startForeground(SHARING_NOTIFICATION, notice(SHARING, getString(R.string.waiting_for_controller),
                getString(R.string.receive_approval_hint), R.string.receive_stop_waiting), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE);
        running = this;
        listening = true;
        publish();
    }

    private void startCapture(Intent intent) {
        try {
            if (consent == null || consent.isDone()) { finish(); return; }
            Intent consent = intent.getParcelableExtra(PROJECTION, Intent.class);
            if (consent == null) throw new IllegalStateException(getString(R.string.projection_permission_missing));
            startForeground(SHARING_NOTIFICATION, notice(SHARING, getString(R.string.sharing_this_phone),
                    getString(R.string.waiting_for_enrolled_controller), R.string.stop_sharing),
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE | ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION);
            var projection = getSystemService(MediaProjectionManager.class).getMediaProjection(Activity.RESULT_OK, consent);
            if (projection == null) throw new IllegalStateException(getString(R.string.projection_unavailable));
            capture = new PhoneCapture(this, projection, () -> main.post(this::finish));
            if (!this.consent.complete(true)) { finish(); return; }
            this.consent = null;
            publish();
        } catch (RuntimeException problem) { failed(problem); }
    }

    private void prepare() {
        try {
            var access = new PhoneAccess(this);
            var enrolled = access.load();
            if (enrolled == null || enrolled.relay() == null) throw new IllegalStateException(getString(R.string.set_up_private_access_first));
            var result = new PhoneReceiver(deviceName(this), true, getSystemService(ConnectivityManager.class), enrolled.relay(),
                    (mobileKey, controller, discovery) -> access.requireAccess(enrolled, mobileKey, null, controller, discovery), () -> capture,
                    this::authorizeCapture, () -> main.post(this::publish), () -> main.post(this::finish));
            main.post(() -> {
                if (closed) { result.close(); return; }
                receiver = result;
                result.start();
                publish();
            });
        } catch (Exception problem) { main.post(() -> { if (!closed) failed(problem); }); }
    }

    void requestCapture(String controller, CompletableFuture<Boolean> approval) {
        if (closed || approval.isDone()) { approval.complete(false); return; }
        consent = approval;
        error = "";
        // Only a visible activity can launch Android's screen-sharing prompt.
        if (listener == null)
            getSystemService(NotificationManager.class).notify(REQUEST_NOTIFICATION,
                    notice(CONTROLLER, getString(R.string.receive_request), getString(R.string.receive_request_hint, controller), R.string.cancel));
        publish();
    }

    private boolean authorizeCapture(String controller) {
        var approval = new CompletableFuture<Boolean>();
        main.post(() -> requestCapture(controller, approval));
        try { return approval.get(45, TimeUnit.SECONDS); }
        catch (InterruptedException stopped) { approval.complete(false); Thread.currentThread().interrupt(); }
        catch (Exception expired) { approval.complete(false); }
        return approval.getNow(false);
    }

    private void failed(Exception problem) {
        error = UiError.message(this, problem, R.string.phone_sharing_failed);
        finish();
    }

    private void finish() {
        close();
        stopSelf();
    }

    static String description(Context context, State value) {
        return context.getString(PhoneTouch.ready() ? R.string.controller_viewing_and_controlling : R.string.controller_viewing,
                value.controller());
    }

    static boolean sessionNotificationEnabled(Context context) {
        var notices = context.getSystemService(NotificationManager.class);
        var channel = notices.getNotificationChannel(CONTROLLER);
        return notices.areNotificationsEnabled() && channel != null && channel.getImportance() != NotificationManager.IMPORTANCE_NONE;
    }

    static boolean hasSessionNotification(Context context) {
        var notices = context.getSystemService(NotificationManager.class);
        if (!notices.areNotificationsEnabled()) return false;
        for (var notice : notices.getActiveNotifications()) {
            if (notice.getId() == CONTROLLER_NOTIFICATION) return true;
        }
        return false;
    }

    private Notification notice(String channel, String title, String detail, int stopLabel) {
        int flags = PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT;
        var view = PendingIntent.getActivity(this, 1, new Intent(this, MainActivity.class).setAction(VIEW_SESSION)
                .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP | Intent.FLAG_ACTIVITY_SINGLE_TOP), flags);
        var stop = PendingIntent.getService(this, 2, new Intent(this, PhoneReceiveService.class).setAction(STOP), flags);
        var notice = new Notification.Builder(this, channel).setSmallIcon(R.drawable.ic_launcher).setContentTitle(title).setContentText(detail)
                .setStyle(new Notification.BigTextStyle().bigText(detail)).setContentIntent(view).setOngoing(true)
                .setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
                .setCategory(Notification.CATEGORY_STATUS).setVisibility(Notification.VISIBILITY_PRIVATE);
        if (stopLabel == R.string.stop_sharing)
            notice.addAction(new Notification.Action.Builder(null, getString(R.string.view_session), view).build());
        return notice.addAction(new Notification.Action.Builder(null, getString(stopLabel), stop).build()).build();
    }

    private void publish() {
        if (closed) return;
        updateScreen();
        if (consent != null && Boolean.FALSE.equals(consent.getNow(null)))
            error = getString(R.string.projection_permission_missing);
        var host = receiver;
        String controller = host == null ? "" : host.controller();
        boolean connected = capture != null && !controller.isEmpty();
        boolean newlyConnected = connected && connectedAt == 0;
        if (!connected) connectedAt = 0;
        else if (newlyConnected) connectedAt = SystemClock.elapsedRealtime();
        var snapshot = new State(listening, capture != null, consent != null && !consent.isDone(), host != null && host.relayReady(),
                host == null ? "" : host.endpoint(), controller, error, connectedAt);
        state = snapshot;
        if (newlyConnected && canReceive(this)) {
            getSystemService(NotificationManager.class).notify(SHARING_NOTIFICATION,
                    notice(SHARING, getString(R.string.sharing_this_phone), description(this, snapshot), R.string.stop_sharing));
            getSystemService(NotificationManager.class).notify(CONTROLLER_NOTIFICATION,
                    notice(CONTROLLER, getString(PhoneTouch.ready() ? R.string.remote_control_active : R.string.phone_screen_shared),
                            description(this, snapshot), R.string.stop_sharing));
        }
        if (listener != null) listener.run();
    }

    // Sharing continues in other apps, where our activity's KEEP_SCREEN_ON flag has no effect.
    @SuppressWarnings("deprecation")
    private void updateScreen() {
        main.removeCallbacks(renewScreen);
        long remaining = closed || capture == null || receiver == null ? 0 : receiver.screenTimeLeft();
        if (remaining == 0) {
            if (screen != null && screen.isHeld()) screen.release();
            return;
        }
        var power = getSystemService(PowerManager.class);
        if (power.isInteractive()) {
            if (screen == null) {
                screen = power.newWakeLock(PowerManager.SCREEN_BRIGHT_WAKE_LOCK, "RemoteDebugger:PhoneSupport");
                screen.setReferenceCounted(false);
            }
            screen.acquire(remaining);
        }
        main.postDelayed(renewScreen, Math.max(1000, remaining / 2));
    }

    private void close() {
        if (closed) return;
        closed = true;
        updateScreen();
        if (consent != null) consent.complete(false);
        if (receiver != null) receiver.close();
        if (capture != null) capture.close();
        network.shutdownNow();
        getSystemService(NotificationManager.class).cancel(REQUEST_NOTIFICATION);
        getSystemService(NotificationManager.class).cancel(CONTROLLER_NOTIFICATION);
        stopForeground(STOP_FOREGROUND_REMOVE);
        if (running == this) running = null;
        state = new State(false, false, false, false, "", "", error, 0);
        if (listener != null) listener.run();
    }

    @Override public void onDestroy() {
        unregisterReceiver(shutdown);
        close();
        super.onDestroy();
    }
}
