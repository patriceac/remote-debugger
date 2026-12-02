package com.patrice.remotedebugger;

import android.app.Dialog;
import android.content.Intent;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.media.projection.MediaProjectionConfig;
import android.media.projection.MediaProjectionManager;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.view.Gravity;
import android.view.View;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

import static com.patrice.remotedebugger.MobileUi.*;

final class ReceiveSupport {
    static final int CAPTURE_REQUEST = 5, NOTICE_PERMISSION = 6;
    private static final int RED = 0xffff6d72, TEAL = 0xff15c7b5;
    private static final long AUTO_HIDE_MS = 8_000;
    private final MainActivity activity;
    private final MobileUi ui;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final Runnable countdown = this::updateCountdown;
    private Dialog notice;
    private long noticedAt;
    private TextView countdownText;
    private View countdownFill, countdownTrack;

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

    void render(FrameLayout parent, boolean enrolled, boolean back) {
        var state = PhoneReceiveService.state();
        var content = ui.content(parent);
        var header = ui.row();
        var backSpec = new LinearLayout.LayoutParams(ui.dp(37), ui.dp(52));
        backSpec.leftMargin = -ui.dp(8);
        if (back) header.addView(ui.iconButton("Back", activity.getString(R.string.back), activity::closeReceiveSupport), backSpec);
        else header.setMinimumHeight(ui.dp(52));
        header.addView(ui.text(activity.getString(R.string.receive_support), 26, TEXT, true));
        content.addView(header, new LinearLayout.LayoutParams(FILL, WRAP));
        ui.space(content, 22);
        String name = Build.MODEL == null || Build.MODEL.isBlank() ? activity.getString(R.string.android_phone) : Build.MODEL;
        content.addView(ui.text(name, 25, TEXT, true));
        ui.space(content, 7);
        var status = ui.row();
        var dot = new View(activity);
        dot.setBackground(ui.shape(state.listening() ? GREEN : MUTED, 0, 8));
        var dotSpec = new LinearLayout.LayoutParams(ui.dp(13), ui.dp(13)); dotSpec.rightMargin = ui.dp(11);
        status.addView(dot, dotSpec);
        status.addView(ui.text(!state.controller().isEmpty() ? activity.getString(R.string.connected_to_controller, state.controller())
                : activity.getString(state.pendingCapture() ? R.string.waiting_for_android_sharing
                : state.listening() ? R.string.waiting_for_controller : R.string.ready_to_share), 17, TEXT, false));
        content.addView(status, new LinearLayout.LayoutParams(FILL, WRAP));
        ui.space(content, 17);
        ui.divider(content);
        if (state.listening()) {
            line(content, activity.getString(R.string.local_address), state.address().isEmpty() ? activity.getString(R.string.unavailable) : state.address(), TEXT);
            line(content, activity.getString(R.string.private_relay), activity.getString(state.relay() ? R.string.ready : R.string.connecting), BLUE);
            ui.space(content, 12); ui.divider(content);
        }
        boolean touch = PhoneTouch.ready();
        line(content, activity.getString(R.string.screen_sharing), activity.getString(state.sharing() ? R.string.on : R.string.off), state.sharing() ? GREEN : MUTED);
        line(content, activity.getString(R.string.touch_control), activity.getString(touch ? R.string.on : R.string.off), touch ? GREEN : MUTED);
        if (!state.error().isEmpty()) {
            ui.space(content, 12);
            content.addView(ui.text(state.error(), 15, RED, false));
        }
        ui.space(content, 24);
        if (enrolled && !touch) {
            content.addView(ui.button(activity.getString(R.string.enable_touch_control), activity::openTouchSetup),
                    new LinearLayout.LayoutParams(FILL, WRAP));
            ui.space(content, 10);
        }
        if (state.listening()) {
            var stop = ui.button(activity.getString(R.string.stop_sharing), () -> PhoneReceiveService.stop(activity));
            stop.setTextColor(RED); stop.setBackground(ui.shape(BACK, RED, 8));
            content.addView(stop, new LinearLayout.LayoutParams(FILL, WRAP));
        } else if (enrolled) {
            content.addView(ui.button(activity.getString(R.string.start_sharing), activity::enableReceiver), new LinearLayout.LayoutParams(FILL, WRAP));
        } else content.addView(ui.button(activity.getString(R.string.set_up_phone_access), activity::settings), new LinearLayout.LayoutParams(FILL, WRAP));
    }

    private void line(LinearLayout content, String label, String value, int ink) {
        var row = ui.row();
        row.addView(ui.text(label, 16, TEXT, false), new LinearLayout.LayoutParams(0, WRAP, 1));
        row.addView(ui.text(value, 16, ink, false));
        content.addView(row, new LinearLayout.LayoutParams(FILL, ui.dp(45)));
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
