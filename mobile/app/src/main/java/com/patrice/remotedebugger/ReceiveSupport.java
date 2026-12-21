package com.patrice.remotedebugger;

import android.app.Dialog;
import android.content.Intent;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.ColorDrawable;
import android.media.projection.MediaProjectionConfig;
import android.media.projection.MediaProjectionManager;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.text.Layout;
import android.view.Gravity;
import android.view.View;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import static com.patrice.remotedebugger.MobileUi.*;

final class ReceiveSupport {
    static final int CAPTURE_REQUEST = 5, NOTICE_PERMISSION = 6;
    private static final int TEAL = 0xff15c7b5;
    private static final long AUTO_HIDE_MS = 8_000;
    private final MainActivity activity;
    private final MobileUi ui;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final Runnable countdown = this::updateCountdown;
    private Dialog notice;
    private long noticedAt;
    private TextView countdownText;
    private View countdownFill, countdownTrack;
    private boolean detailsExpanded;

    ReceiveSupport(MainActivity activity, MobileUi ui) { this.activity = activity; this.ui = ui; }

    void renderActivationBackdrop(FrameLayout parent) {
        var content = ui.content(parent);
        ui.space(content, 32);
        content.addView(ui.text(activity.getString(R.string.receive_support), 27, TEXT, true));
        ui.space(content, 20);
        var status = ui.row();
        var check = ui.text("✓", 16, BLUE, true);
        check.setGravity(Gravity.CENTER);
        check.setBackground(ui.shape(BACK, BLUE, 14));
        status.addView(check, new LinearLayout.LayoutParams(ui.dp(27), ui.dp(27)));
        var label = new LinearLayout.LayoutParams(WRAP, WRAP);
        label.leftMargin = ui.dp(15);
        status.addView(ui.text(activity.getString(R.string.ready_to_share), 20, TEXT, false), label);
        content.addView(status);
    }

    record Panel(int status, String name, int message, int action) {}

    static Panel panel(PhoneReceiveService.State state, String phone, boolean enrolled, boolean touch, boolean notifications) {
        if (state.activelySharing())
            return new Panel(R.string.receive_sharing_on, state.controller(),
                    touch ? R.string.receive_can_control : R.string.receive_can_view, R.string.stop_sharing);
        if (state.sharing())
            return new Panel(R.string.waiting_for_controller, phone, R.string.receive_no_viewer, R.string.stop_sharing);
        if (state.pendingCapture())
            return new Panel(R.string.waiting_for_android_sharing, phone, R.string.receive_approval_hint, R.string.cancel);
        if (state.listening())
            return new Panel(R.string.waiting_for_controller, phone, R.string.receive_waiting_hint, R.string.receive_stop_waiting);
        if (enrolled && !notifications)
            return new Panel(R.string.notifications_required, phone, R.string.receive_notifications_hint, R.string.allow_notifications);
        if (enrolled)
            return new Panel(R.string.ready_to_share, phone, R.string.receive_approval_hint, R.string.start_sharing);
        return new Panel(R.string.receive_setup_required, phone, R.string.receive_setup_hint, R.string.set_up_phone_access);
    }

    void render(FrameLayout parent, boolean enrolled, boolean back) {
        var state = PhoneReceiveService.state();
        boolean touch = PhoneTouch.ready();
        var panel = panel(state, PhoneReceiveService.deviceName(activity), enrolled, touch, PhoneReceiveService.canReceive(activity));
        if (!back && panel.action() == R.string.allow_notifications) {
            var setup = new PairingPage(ui);
            setup.header(R.string.receive_support, null, ui.iconButton("Settings", activity.getString(R.string.settings), activity::settings));
            setup.paired(activity, touch);
            parent.addView(setup.root, new FrameLayout.LayoutParams(FILL, FILL));
            return;
        }
        var page = ui.column();
        parent.addView(page, new FrameLayout.LayoutParams(FILL, FILL));
        page.addView(ui.pageHeader(activity.getString(R.string.receive_support), back ? activity::closeReceiveSupport : null,
                ui.iconButton("Settings", activity.getString(R.string.settings), activity::settings)));

        var scroll = new ScrollView(activity);
        page.addView(scroll, new LinearLayout.LayoutParams(FILL, 0, 1));
        var content = ui.column();
        content.setGravity(Gravity.CENTER_HORIZONTAL);
        content.setPadding(ui.dp(16), ui.dp(activity.getResources().getConfiguration().screenHeightDp < 640 ? 20 : 69),
                ui.dp(16), ui.dp(16));
        scroll.addView(content, new ScrollView.LayoutParams(FILL, WRAP));
        var devices = new ImageView(activity);
        devices.setImageResource(R.drawable.ic_receive_connection);
        devices.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        content.addView(devices, new LinearLayout.LayoutParams(ui.dp(216), ui.dp(90)));
        ui.space(content, 30);

        int tint = state.activelySharing() ? GREEN : state.listening() ? BLUE : MUTED;
        var status = ui.row();
        status.setGravity(Gravity.CENTER);
        var dot = new View(activity);
        dot.setBackground(ui.shape(tint, 0, 6));
        var dotSpec = new LinearLayout.LayoutParams(ui.dp(11), ui.dp(11)); dotSpec.rightMargin = ui.dp(10);
        status.addView(dot, dotSpec);
        var label = ui.text(activity.getString(panel.status()), 18, tint, true);
        label.setGravity(Gravity.CENTER);
        status.addView(label);
        content.addView(status);
        ui.space(content, 17);
        var name = ui.text(panel.name(), 35, TEXT, true);
        name.setTypeface(Typeface.DEFAULT_BOLD);
        name.setGravity(Gravity.CENTER);
        name.setAccessibilityHeading(true);
        content.addView(name);
        ui.space(content, 5);
        var message = ui.text(activity.getString(panel.message()), 21, TEXT, false);
        message.setGravity(Gravity.CENTER);
        message.setBreakStrategy(Layout.BREAK_STRATEGY_BALANCED);
        message.setLineSpacing(ui.dp(2), 1);
        message.setMaxWidth(ui.dp(268));
        content.addView(message, new LinearLayout.LayoutParams(WRAP, WRAP));
        if (!state.error().isEmpty()) {
            ui.space(content, 12);
            content.addView(ui.text(state.error(), 15, RED, false));
        }
        if (enrolled || state.listening()) {
            ui.space(content, 48);
            details(content, state, touch);
        }
        if (enrolled && !touch && !state.pendingCapture()) {
            ui.space(content, 16);
            content.addView(ui.button(activity.getString(R.string.enable_touch_control), activity::openTouchSetup),
                    new LinearLayout.LayoutParams(FILL, WRAP));
        }

        var button = ui.row();
        button.setGravity(Gravity.CENTER);
        button.setMinimumHeight(ui.dp(56));
        button.setPadding(ui.dp(12), ui.dp(8), ui.dp(12), ui.dp(8));
        button.setBackground(ui.shape(state.sharing() ? RED : state.listening() ? BAR : BLUE, 0, 12));
        if (state.sharing()) {
            var stop = new View(activity);
            stop.setBackground(ui.shape(BACK, 0, 2));
            var iconSpec = new LinearLayout.LayoutParams(ui.dp(15), ui.dp(15)); iconSpec.rightMargin = ui.dp(15);
            button.addView(stop, iconSpec);
        }
        String action = activity.getString(panel.action());
        var title = ui.text(action, 19, state.listening() && !state.sharing() ? TEXT : BACK, true);
        title.setGravity(Gravity.CENTER);
        button.addView(title);
        button.setContentDescription(action);
        ui.action(button, state.listening() ? () -> PhoneReceiveService.stop(activity)
                : enrolled ? activity::enableReceiver : activity::settings);
        var spec = new LinearLayout.LayoutParams(FILL, WRAP);
        spec.setMargins(ui.dp(11), ui.dp(8), ui.dp(11), ui.dp(10));
        page.addView(button, spec);
    }

    private void details(LinearLayout content, PhoneReceiveService.State state, boolean touch) {
        ui.divider(content);
        var row = ui.row();
        row.setMinimumHeight(ui.dp(52));
        row.setPadding(ui.dp(11), 0, ui.dp(11), 0);
        row.addView(ui.text(activity.getString(R.string.connection_details), 18, TEXT, false), new LinearLayout.LayoutParams(0, WRAP, 1));
        var arrow = ui.icon("Next", TEXT);
        row.addView(arrow, new LinearLayout.LayoutParams(ui.dp(22), ui.dp(22)));
        content.addView(row, new LinearLayout.LayoutParams(FILL, WRAP));
        ui.divider(content);
        var fields = ui.column();
        fields.setPadding(ui.dp(11), 0, ui.dp(11), 0);
        if (state.listening()) {
            line(fields, activity.getString(R.string.local_address), state.address().isEmpty() ? activity.getString(R.string.unavailable) : state.address(), TEXT);
            line(fields, activity.getString(R.string.private_relay), activity.getString(state.relay() ? R.string.ready : R.string.connecting), BLUE);
        }
        line(fields, activity.getString(R.string.screen_sharing), activity.getString(state.activelySharing() ? R.string.on : R.string.off), state.activelySharing() ? GREEN : MUTED);
        line(fields, activity.getString(R.string.touch_control), activity.getString(touch ? R.string.on : R.string.off), touch ? GREEN : MUTED);
        content.addView(fields, new LinearLayout.LayoutParams(FILL, WRAP));
        Runnable update = () -> {
            fields.setVisibility(detailsExpanded ? View.VISIBLE : View.GONE);
            arrow.setRotation(detailsExpanded ? -90 : 90);
            row.setStateDescription(activity.getString(detailsExpanded ? R.string.receive_expanded : R.string.receive_collapsed));
        };
        update.run();
        ui.action(row, () -> { detailsExpanded = !detailsExpanded; update.run(); });
    }

    private void line(LinearLayout content, String label, String value, int ink) {
        var row = ui.row();
        row.setMinimumHeight(ui.dp(45));
        row.addView(ui.text(label, 16, TEXT, false), new LinearLayout.LayoutParams(0, WRAP, 1));
        var detail = ui.text(value, 16, ink, false);
        detail.setGravity(Gravity.END);
        row.addView(detail, new LinearLayout.LayoutParams(0, WRAP, 1));
        content.addView(row, new LinearLayout.LayoutParams(FILL, WRAP));
        ui.divider(content);
    }

    void requestCapture() {
        var projection = activity.getSystemService(MediaProjectionManager.class);
        Intent request = Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
                ? projection.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay()) : projection.createScreenCaptureIntent();
        activity.startActivityForResult(request, CAPTURE_REQUEST);
    }

    void showNotice() {
        var state = PhoneReceiveService.state();
        long connectedAt = state.connectedAt();
        if (connectedAt == noticedAt) return;
        noticedAt = connectedAt;
        stopShowingNotice();
        if (connectedAt == 0 || remainingMillis(connectedAt, SystemClock.elapsedRealtime()) == 0) return;

        notice = new Dialog(activity);
        var surface = ui.column();
        surface.setBackground(ui.shape(BAR, EDGE, 11));
        surface.setClipToOutline(true);
        var accent = ui.shape(TEAL, 0, 0);
        accent.setSize(ui.dp(4), 1);
        surface.setForeground(accent);
        surface.setForegroundGravity(Gravity.START | Gravity.FILL_VERTICAL);
        var content = ui.column();
        content.setPadding(ui.dp(19), ui.dp(11), ui.dp(10), ui.dp(10));
        var top = ui.row();
        top.addView(ui.icon("Devices", TEXT), new LinearLayout.LayoutParams(ui.dp(30), ui.dp(30)));
        var title = new LinearLayout.LayoutParams(0, WRAP, 1); title.leftMargin = ui.dp(11);
        top.addView(ui.text(activity.getString(PhoneTouch.ready() ? R.string.remote_control_active : R.string.phone_screen_shared), 19, TEXT, true), title);
        top.addView(ui.iconButton("Close", activity.getString(R.string.dismiss_notice), this::dismissNotice), new LinearLayout.LayoutParams(ui.dp(34), ui.dp(42)));
        content.addView(top);
        var message = ui.text(PhoneReceiveService.description(activity, state), 16, TEXT, false);
        message.setPadding(0, ui.dp(8), ui.dp(13), ui.dp(8));
        content.addView(message);
        var actions = ui.row();
        action(actions, activity.getString(R.string.view_session), BLUE, 0, () -> { dismissNotice(); activity.openReceiveSupport(); });
        action(actions, activity.getString(R.string.stop_sharing), RED, 32, () -> { stopShowingNotice(); PhoneReceiveService.stop(activity); });
        content.addView(actions);
        surface.addView(content, new LinearLayout.LayoutParams(FILL, WRAP));
        boolean autoHide = PhoneReceiveService.sessionNotificationEnabled(activity);
        if (autoHide) {
            countdownText = ui.text("", 13, MUTED, false);
            content.addView(countdownText, new LinearLayout.LayoutParams(FILL, WRAP));
            var track = new FrameLayout(activity);
            track.setBackgroundColor(EDGE);
            countdownTrack = track;
            countdownFill = new View(activity);
            countdownFill.setBackgroundColor(TEAL);
            countdownFill.setPivotX(0);
            track.addView(countdownFill, new FrameLayout.LayoutParams(FILL, FILL));
            surface.addView(track, new LinearLayout.LayoutParams(FILL, ui.dp(4)));
        }
        notice.setContentView(surface);
        notice.show();
        var window = notice.getWindow();
        window.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
        window.setLayout(Math.min(ui.dp(440), activity.getResources().getDisplayMetrics().widthPixels - ui.dp(32)), WRAP);
        var placement = window.getAttributes();
        placement.y = Math.min(ui.dp(48), activity.getResources().getDisplayMetrics().heightPixels / 16);
        window.setAttributes(placement);
        if (autoHide) updateCountdown();
    }

    static long remainingMillis(long connectedAt, long now) {
        return Math.max(0, AUTO_HIDE_MS - Math.max(0, now - connectedAt));
    }

    private void updateCountdown() {
        if (PhoneReceiveService.state().connectedAt() != noticedAt || activity.isFinishing() || activity.isDestroyed()) return;
        long remaining = remainingMillis(noticedAt, SystemClock.elapsedRealtime());
        if (remaining == 0) {
            if (PhoneReceiveService.hasSessionNotification(activity)) {
                dismissNotice();
                activity.moveTaskToBack(true);
            } else if (countdownText != null) {
                countdownText.setVisibility(View.GONE);
                countdownTrack.setVisibility(View.GONE);
            }
            return;
        }
        if (countdownText != null) {
            countdownText.setText(activity.getString(R.string.app_hides_in_seconds, (remaining + 999) / 1000));
            countdownFill.setScaleX((float) remaining / AUTO_HIDE_MS);
        }
        main.postDelayed(countdown, Math.min(50, remaining));
    }

    private void action(LinearLayout row, String label, int tint, int inset, Runnable run) {
        var text = ui.text(label, 16, tint, true);
        text.setGravity(Gravity.CENTER);
        text.setOnClickListener(v -> run.run());
        var layout = new LinearLayout.LayoutParams(WRAP, ui.dp(43));
        layout.setMarginStart(ui.dp(inset));
        row.addView(text, layout);
    }

    void stopShowingNotice() {
        main.removeCallbacks(countdown);
        dismissNotice();
    }

    private void dismissNotice() {
        if (notice != null) { notice.dismiss(); notice = null; }
        countdownText = null;
        countdownFill = countdownTrack = null;
    }
}
