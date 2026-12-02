package com.patrice.remotedebugger;

import android.app.Dialog;
import android.content.Intent;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.media.projection.MediaProjectionConfig;
import android.media.projection.MediaProjectionManager;
import android.os.Build;
import android.provider.Settings;
import android.view.Gravity;
import android.view.View;
import android.widget.FrameLayout;
import android.widget.LinearLayout;

import static com.patrice.remotedebugger.MobileUi.*;

final class ReceiveSupport {
    static final int CAPTURE_REQUEST = 5, NOTICE_PERMISSION = 6;
    private static final int RED = 0xffff6d72, TEAL = 0xff15c7b5;
    private final MainActivity activity;
    private final MobileUi ui;
    private Dialog notice;
    private String noticed = "";

    ReceiveSupport(MainActivity activity, MobileUi ui) { this.activity = activity; this.ui = ui; }

    void render(FrameLayout parent, boolean enrolled) {
        var state = PhoneReceiveService.state();
        var content = ui.content(parent);
        var header = ui.row();
        var backSpec = new LinearLayout.LayoutParams(ui.dp(37), ui.dp(52));
        backSpec.leftMargin = -ui.dp(8);
        header.addView(ui.iconButton("Back", "Back", activity::closeReceiveSupport), backSpec);
        header.addView(ui.text("Receive support", 26, TEXT, true));
        content.addView(header, new LinearLayout.LayoutParams(FILL, WRAP));
        ui.space(content, 22);
        content.addView(ui.text(PhoneReceiveService.deviceName(), 25, TEXT, true));
        ui.space(content, 7);
        var status = ui.row();
        var dot = new View(activity);
        dot.setBackground(ui.shape(state.listening() ? GREEN : MUTED, 0, 8));
        var dotSpec = new LinearLayout.LayoutParams(ui.dp(13), ui.dp(13)); dotSpec.rightMargin = ui.dp(11);
        status.addView(dot, dotSpec);
        status.addView(ui.text(!state.controller().isEmpty() ? "Connected to " + state.controller()
                : state.pendingCapture() ? "Waiting for Android screen sharing"
                : state.listening() ? "Waiting for a controller" : "Ready to share", 17, TEXT, false));
        content.addView(status, new LinearLayout.LayoutParams(FILL, WRAP));
        ui.space(content, 17);
        ui.divider(content);
        if (state.listening()) {
            line(content, "Local address", state.address().isEmpty() ? "Unavailable" : state.address(), TEXT);
            line(content, "Private relay", state.relay() ? "Ready" : "Connecting…", BLUE);
            ui.space(content, 12); ui.divider(content);
        }
        boolean touch = PhoneTouch.ready();
        line(content, "Screen sharing", state.sharing() ? "On" : "Off", state.sharing() ? GREEN : MUTED);
        line(content, "Touch control", touch ? "On" : "Off", touch ? GREEN : MUTED);
        if (!state.error().isEmpty()) {
            ui.space(content, 12);
            content.addView(ui.text(state.error(), 15, RED, false));
        }
        ui.space(content, 24);
        if (state.listening()) {
            var stop = ui.button("Stop sharing", () -> PhoneReceiveService.stop(activity));
            stop.setTextColor(RED); stop.setBackground(ui.shape(BACK, RED, 8));
            content.addView(stop, new LinearLayout.LayoutParams(FILL, WRAP));
        } else if (enrolled) {
            if (!touch) {
                content.addView(ui.button("Enable touch control", () -> activity.startActivity(new Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))),
                        new LinearLayout.LayoutParams(FILL, WRAP));
                ui.space(content, 10);
            }
            content.addView(ui.button("Start sharing", activity::enableReceiver), new LinearLayout.LayoutParams(FILL, WRAP));
        } else content.addView(ui.button("Set up phone access", activity::settings), new LinearLayout.LayoutParams(FILL, WRAP));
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
        if (state.controller().isEmpty()) { noticed = ""; dismissNotice(); return; }
        if (state.controller().equals(noticed)) return;
        noticed = state.controller();
        dismissNotice();
        notice = new Dialog(activity);
        var surface = new FrameLayout(activity);
        surface.setBackground(ui.shape(BAR, EDGE, 11));
        surface.setClipToOutline(true);
        var accent = new View(activity); accent.setBackgroundColor(TEAL);
        surface.addView(accent, new FrameLayout.LayoutParams(ui.dp(4), FILL, Gravity.START));
        var content = ui.column();
        content.setPadding(ui.dp(19), ui.dp(11), ui.dp(10), ui.dp(10));
        var top = ui.row();
        top.addView(ui.icon("Computers", TEXT), new LinearLayout.LayoutParams(ui.dp(30), ui.dp(30)));
        var title = new LinearLayout.LayoutParams(0, WRAP, 1); title.leftMargin = ui.dp(11);
        top.addView(ui.text(PhoneTouch.ready() ? "Remote control active" : "Phone screen shared", 19, TEXT, true), title);
        top.addView(ui.iconButton("Close", "Dismiss notice", this::dismissNotice), new LinearLayout.LayoutParams(ui.dp(34), ui.dp(42)));
        content.addView(top);
        var message = ui.text(PhoneReceiveService.description(state), 16, TEXT, false);
        message.setPadding(0, ui.dp(8), ui.dp(13), ui.dp(8));
        content.addView(message);
        var actions = ui.row(); actions.setGravity(Gravity.END | Gravity.CENTER_VERTICAL);
        action(actions, "View session", BLUE, () -> { dismissNotice(); activity.openReceiveSupport(); });
        action(actions, "Stop sharing", RED, () -> { dismissNotice(); PhoneReceiveService.stop(activity); });
        content.addView(actions);
        surface.addView(content, new FrameLayout.LayoutParams(FILL, WRAP));
        notice.setContentView(surface);
        notice.show();
        notice.getWindow().setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
        notice.getWindow().setLayout(Math.min(ui.dp(440), activity.getResources().getDisplayMetrics().widthPixels - ui.dp(32)), WRAP);
    }

    private void action(LinearLayout row, String label, int tint, Runnable run) {
        var text = ui.text(label, 16, tint, true);
        text.setGravity(Gravity.CENTER);
        text.setPadding(ui.dp(14), 0, ui.dp(14), 0);
        text.setOnClickListener(v -> run.run());
        row.addView(text, new LinearLayout.LayoutParams(WRAP, ui.dp(43)));
    }

    void dismissNotice() { if (notice != null) { notice.dismiss(); notice = null; } }
}
