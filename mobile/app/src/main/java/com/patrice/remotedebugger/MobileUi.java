package com.patrice.remotedebugger;

import android.animation.ValueAnimator;
import android.app.Dialog;
import android.content.Context;
import android.content.res.ColorStateList;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.Typeface;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.text.TextUtils;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.animation.Animation;
import android.view.animation.LinearInterpolator;
import android.view.animation.RotateAnimation;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;

import java.util.function.Consumer;

final class MobileUi {
    static final int BACK = 0xff101318, BAR = 0xff1b1f27, EDGE = 0xff363b44, TEXT = 0xfff7f8fb;
    static final int MUTED = 0xffbabfc9, BLUE = 0xff7ebfff, GREEN = 0xff74ed93, RED = 0xffff696b;
    static final int FILL = ViewGroup.LayoutParams.MATCH_PARENT, WRAP = ViewGroup.LayoutParams.WRAP_CONTENT;
    final Context context;
    MobileUi(Context context) { this.context = context; }

    int dp(float v) { return Math.round(v * context.getResources().getDisplayMetrics().density); }
    LinearLayout column() { var v = new LinearLayout(context); v.setOrientation(LinearLayout.VERTICAL); return v; }
    LinearLayout row() { var v = new LinearLayout(context); v.setGravity(Gravity.CENTER_VERTICAL); return v; }

    TextView text(String value, int size, int color, boolean bold) {
        var v = new TextView(context);
        v.setText(value);
        v.setTextColor(color);
        v.setTextSize(size);
        v.setIncludeFontPadding(false);
        if (bold) v.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        return v;
    }

    void divider(LinearLayout parent) {
        var line = new View(context); line.setBackgroundColor(EDGE);
        parent.addView(line, new LinearLayout.LayoutParams(FILL, dp(1)));
    }

    void space(LinearLayout parent, int size) { parent.addView(new View(context), new LinearLayout.LayoutParams(FILL, dp(size))); }

    LinearLayout content(ViewGroup parent) {
        var scroll = new ScrollView(context);
        scroll.setFillViewport(true);
        scroll.setClipToPadding(false);
        parent.addView(scroll, new ViewGroup.LayoutParams(FILL, FILL));
        var layout = column();
        layout.setPadding(dp(16), dp(12), dp(16), dp(20));
        scroll.addView(layout, new ScrollView.LayoutParams(FILL, WRAP));
        return layout;
    }

    String[] strings(int... resources) {
        String[] labels = new String[resources.length];
        for (int i = 0; i < resources.length; i++) labels[i] = context.getString(resources[i]);
        return labels;
    }

    void title(LinearLayout parent, String label, View action) {
        var row = row(); row.setMinimumHeight(dp(52));
        row.addView(text(label, 29, TEXT, true), new LinearLayout.LayoutParams(0, WRAP, 1));
        if (action != null) row.addView(action, new LinearLayout.LayoutParams(dp(42), dp(48)));
        parent.addView(row, new LinearLayout.LayoutParams(FILL, WRAP));
    }

    LinearLayout pageHeader(String title, Runnable back, View... actions) {
        var header = column();
        var bar = row();
        bar.setMinimumHeight(dp(72));
        bar.setPadding(dp(back == null ? 20 : 6), 0, dp(8), 0);
        if (back != null) bar.addView(iconButton("Back", context.getString(R.string.back), back), new LinearLayout.LayoutParams(dp(48), dp(48)));
        var label = text(title, 26, TEXT, true);
        label.setTypeface(Typeface.DEFAULT_BOLD);
        bar.addView(label, new LinearLayout.LayoutParams(0, WRAP, 1));
        for (var action : actions) bar.addView(action, new LinearLayout.LayoutParams(dp(48), dp(48)));
        header.addView(bar);
        divider(header);
        return header;
    }

    View refreshButton(boolean refreshing, Runnable refresh) {
        if (!refreshing) return iconButton("Refresh", context.getString(R.string.refresh), refresh);
        var container = new FrameLayout(context);
        container.setContentDescription(context.getString(R.string.refreshing_devices));
        var spinner = new Icon("Refreshing", BLUE);
        container.addView(spinner, new FrameLayout.LayoutParams(dp(25), dp(25), Gravity.CENTER));
        if (ValueAnimator.areAnimatorsEnabled()) {
            var rotation = new RotateAnimation(0, 360, Animation.RELATIVE_TO_SELF, .5f, Animation.RELATIVE_TO_SELF, .5f);
            rotation.setDuration(900);
            rotation.setInterpolator(new LinearInterpolator());
            rotation.setRepeatCount(Animation.INFINITE);
            spinner.startAnimation(rotation);
        }
        return container;
    }

    View iconButton(String name, String description, Runnable click) {
        return iconButton(name, description, 25, click);
    }

    private View iconButton(String name, String description, int size, Runnable click) {
        var container = new android.widget.FrameLayout(context);
        var icon = new Icon(name, TEXT);
        container.addView(icon, new android.widget.FrameLayout.LayoutParams(dp(size), dp(size), Gravity.CENTER));
        container.setContentDescription(description);
        action(container, click);
        return container;
    }

    LinearLayout phoneNavigation(Consumer<String> navigate, Runnable exitFullScreen) {
        var bar = row();
        bar.setBackgroundColor(BACK);
        bar.addView(iconButton("Back chevron", context.getString(R.string.back), 20, () -> navigate.accept("back")), new LinearLayout.LayoutParams(0, FILL, 1));
        bar.addView(iconButton("Home", context.getString(R.string.home), 20, () -> navigate.accept("home")), new LinearLayout.LayoutParams(0, FILL, 1));
        bar.addView(iconButton("Tasks", context.getString(R.string.tasks), 20, () -> navigate.accept("overview")), new LinearLayout.LayoutParams(0, FILL, 1));
        bar.addView(iconButton("Collapse", context.getString(R.string.exit_full_screen), 20, exitFullScreen), new LinearLayout.LayoutParams(0, FILL, 1));
        return bar;
    }

    View icon(String name, int color) { return new Icon(name, color); }

    View receiveButton(PhoneReceiveService.State state, Runnable click) {
        var result = row();
        result.setMinimumHeight(dp(56));
        result.setPadding(dp(16), dp(8), dp(16), dp(8));
        result.setBackground(shape(0xff2b3039, 0, 10));
        boolean active = state.activelySharing();
        String title = active ? context.getString(R.string.sharing_with, state.controller()) :
                context.getString(state.pendingCapture() ? R.string.waiting_for_android_sharing :
                        state.listening() ? R.string.waiting_for_controller : R.string.receive_support);
        if (active || state.listening()) {
            var dot = new View(context);
            dot.setBackground(shape(active ? GREEN : BLUE, 0, 7));
            result.addView(dot, new LinearLayout.LayoutParams(dp(12), dp(12)));
        } else result.addView(icon("Receive", TEXT), new LinearLayout.LayoutParams(dp(26), dp(26)));
        var label = new LinearLayout.LayoutParams(0, WRAP, 1); label.leftMargin = dp(18);
        result.addView(text(title, 18, TEXT, true), label);
        result.addView(icon("Next", TEXT), new LinearLayout.LayoutParams(dp(22), dp(22)));
        result.setContentDescription(title);
        result.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        action(result, click);
        return result;
    }

    TextView link(int label, int color, Runnable click) {
        var button = text(context.getString(label), 17, color, true);
        button.setMinimumHeight(dp(48));
        button.setMinimumWidth(dp(48));
        button.setGravity(Gravity.CENTER);
        button.setPadding(dp(8), 0, dp(8), 0);
        action(button, click);
        return button;
    }

    void device(LinearLayout parent, SupportClient.Peer peer, String name, int status, boolean online,
                Runnable connect, View quickAction, Runnable more) {
        var row = row();
        row.setMinimumHeight(dp(82));
        row.setPadding(dp(13), dp(9), 0, dp(9));
        boolean phone = PhoneReceiver.PLATFORM.equals(peer.platform());
        String kind = phone ? "Phone" : name.matches("(?i).*\\b(laptop|notebook|portable)\\b.*") ? "Laptop" : "Devices";
        row.addView(icon(kind, TEXT), new LinearLayout.LayoutParams(dp(32), dp(32)));
        var labels = column();
        var title = text(name, 19, TEXT, true);
        title.setMaxLines(2);
        title.setEllipsize(TextUtils.TruncateAt.END);
        labels.addView(title);
        space(labels, 5);
        var state = row();
        int color = online ? GREEN : MUTED;
        var dot = new View(context);
        dot.setBackground(shape(color, 0, 6));
        state.addView(dot, new LinearLayout.LayoutParams(dp(10), dp(10)));
        var detail = new LinearLayout.LayoutParams(WRAP, WRAP); detail.leftMargin = dp(10);
        state.addView(text(context.getString(status), 16, color, false), detail);
        labels.addView(state);
        var words = new LinearLayout.LayoutParams(0, WRAP, 1); words.setMargins(dp(20), 0, dp(5), 0);
        row.addView(labels, words);
        if (quickAction != null) row.addView(quickAction);
        if (more != null) row.addView(iconButton("More", context.getString(R.string.actions_for_device, name), 21, more),
                new LinearLayout.LayoutParams(dp(48), dp(48)));
        action(row, connect != null ? connect : more);
        parent.addView(row);
        divider(parent);
    }

    View toolbar(String icon, String name, Runnable click) {
        var layout = column(); layout.setGravity(Gravity.CENTER);
        layout.addView(new Icon(icon, TEXT), new LinearLayout.LayoutParams(dp(23), dp(23)));
        TextView value = text(name, 13, TEXT, false);
        value.setGravity(Gravity.CENTER);
        value.setMaxLines(1);
        value.setAutoSizeTextTypeUniformWithConfiguration(10, 13, 1, android.util.TypedValue.COMPLEX_UNIT_SP);
        var spec = new LinearLayout.LayoutParams(FILL, WRAP); spec.topMargin = dp(5);
        layout.addView(value, spec);
        layout.setContentDescription(name);
        action(layout, click);
        return layout;
    }

    void item(LinearLayout target, String icon, String label, String detail, Runnable click) {
        target.addView(option(icon, label, detail, TEXT, new Icon("Next", MUTED), click));
        divider(target);
    }

    LinearLayout option(String icon, String label, String detail, int color, View end, Runnable click) {
        var row = row();
        row.setMinimumHeight(dp(detail == null ? 48 : 65));
        row.setPadding(dp(2), dp(8), 0, dp(8));
        if (icon != null) row.addView(new Icon(icon, color), new LinearLayout.LayoutParams(dp(24), dp(24)));
        var words = column();
        words.addView(text(label, 16, color, false));
        if (detail != null) {
            space(words, 4);
            words.addView(text(detail, 14, MUTED, false));
        }
        var params = new LinearLayout.LayoutParams(0, WRAP, 1);
        params.setMargins(icon == null ? 0 : dp(20), 0, dp(8), 0);
        row.addView(words, params);
        if (end != null) row.addView(end, end instanceof Icon ? new LinearLayout.LayoutParams(dp(20), dp(20))
                : new LinearLayout.LayoutParams(WRAP, WRAP));
        if (click != null) action(row, click);
        return row;
    }

    View toggle(String icon, int label, String detail, boolean checked, Consumer<Boolean> change) {
        var toggle = new Switch(context);
        toggle.setTrackTintList(new ColorStateList(new int[][]{{android.R.attr.state_checked}, {}}, new int[]{0xff316db2, 0xff62666f}));
        toggle.setChecked(checked);
        toggle.setContentDescription(context.getString(label));
        toggle.setOnCheckedChangeListener((button, on) -> change.accept(on));
        return option(icon, context.getString(label), detail, TEXT, toggle, toggle::toggle);
    }

    Sheet sheet(String title) { return new Sheet(title); }

    final class Sheet extends Dialog {
        final LinearLayout content = column();

        Sheet(String title) {
            super(context);
            requestWindowFeature(Window.FEATURE_NO_TITLE);
            setCanceledOnTouchOutside(true);
            var scroll = new ScrollView(context);
            var surface = shape(BAR, 0, 0);
            float r = dp(18);
            surface.setCornerRadii(new float[]{r, r, r, r, 0, 0, 0, 0});
            scroll.setBackground(surface);
            scroll.setClipToOutline(true);
            content.setPadding(dp(20), dp(10), dp(20), dp(24));
            var handle = new View(context);
            handle.setBackground(shape(0xff898e95, 0, 4));
            var spec = new LinearLayout.LayoutParams(dp(36), dp(5)); spec.gravity = Gravity.CENTER_HORIZONTAL;
            content.addView(handle, spec);
            space(content, 17);
            var heading = text(title, 21, TEXT, true);
            heading.setTypeface(Typeface.DEFAULT_BOLD);
            heading.setAccessibilityHeading(true);
            content.addView(heading);
            space(content, 9);
            scroll.addView(content);
            setContentView(scroll);
            var window = getWindow();
            window.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
            window.setGravity(Gravity.BOTTOM);
            window.setLayout(FILL, WRAP);
            window.setDimAmount(.40f);
        }

        void confirm(int message, int action, Runnable accepted) {
            content.addView(text(context.getString(message), 16, MUTED, false));
            space(content, 16);
            var actions = row();
            actions.setGravity(Gravity.END);
            actions.addView(link(R.string.cancel, MUTED, this::dismiss));
            actions.addView(link(action, RED, () -> { dismiss(); accepted.run(); }));
            content.addView(actions);
            show();
        }

        void add(String icon, int title, Runnable click) { add(icon, title, TEXT, click); }

        void add(String icon, int title, int color, Runnable click) {
            content.addView(option(icon, context.getString(title), null, color,
                    color == TEXT ? new Icon("Next", TEXT) : null, () -> { dismiss(); click.run(); }));
        }
    }

    TextView button(String label, Runnable click) {
        var button = text(label, 16, BLUE, true);
        button.setGravity(Gravity.CENTER);
        button.setMinimumHeight(dp(42));
        button.setPadding(dp(12), dp(8), dp(12), dp(8));
        button.setBackground(shape(BACK, BLUE, 8));
        action(button, click);
        return button;
    }

    GradientDrawable shape(int color, int stroke, int radius) {
        var background = new GradientDrawable();
        background.setColor(color);
        background.setCornerRadius(dp(radius));
        if (stroke != 0) background.setStroke(dp(1), stroke);
        return background;
    }

    void action(View view, Runnable click) {
        view.setFocusable(true);
        view.setForeground(new RippleDrawable(ColorStateList.valueOf(0x337eb6ff), null, shape(0xffffffff, 0, 8)));
        view.setOnClickListener(v -> click.run());
    }

    private final class Icon extends View {
        private final Paint p = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final String name;
        Icon(String name, int color) {
            super(context);
            this.name = name;
            p.setColor(color);
            p.setStrokeWidth(1.7f);
            p.setStrokeCap(Paint.Cap.ROUND);
            p.setStrokeJoin(Paint.Join.ROUND);
            p.setStyle(Paint.Style.STROKE);
            setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
        }

        @Override protected void onDraw(Canvas c) {
            c.save();
            c.scale(getWidth() / 24f, getHeight() / 24f);
            switch (name) {
                case "ChatGPT" -> {
                    var star = new Path();
                    star.moveTo(12, 2);
                    star.cubicTo(14, 9, 15, 10, 22, 12);
                    star.cubicTo(15, 14, 14, 15, 12, 22);
                    star.cubicTo(10, 15, 9, 14, 2, 12);
                    star.cubicTo(9, 10, 10, 9, 12, 2);
                    c.drawPath(star, p);
                }
                case "Send up" -> { poly(c, 5, 11, 12, 4, 19, 11); poly(c, 12, 4, 12, 20); }
                case "Down" -> poly(c, 6, 9, 12, 15, 18, 9);
                case "Laptop" -> {
                    c.drawRoundRect(3, 5, 21, 17, 1, 1, p);
                    poly(c, 1, 20, 23, 20);
                }
                case "Phone" -> {
                    c.drawRoundRect(6, 2, 18, 22, 1.5f, 1.5f, p);
                    poly(c, 11, 19, 13, 19);
                }
                case "Plus" -> { poly(c, 12, 3, 12, 21); poly(c, 3, 12, 21, 12); }
                case "Clock" -> { c.drawCircle(12, 12, 9.5f, p); poly(c, 12, 6, 12, 12, 16, 15); }
                case "Paired" -> {
                    p.setStrokeWidth(1.35f);
                    c.drawCircle(12, 12, 10.5f, p);
                    poly(c, 7, 12, 10.5f, 15.5f, 17.5f, 8.5f);
                }
                case "Bell" -> {
                    var bell = new Path();
                    bell.moveTo(2, 19); bell.quadTo(5, 17, 5, 14); bell.lineTo(5, 10);
                    bell.cubicTo(5, 0, 19, 0, 19, 10); bell.lineTo(19, 14);
                    bell.quadTo(19, 17, 22, 19); bell.close(); c.drawPath(bell, p);
                    poly(c, 12, 1, 12, 2.5f); c.drawArc(10, 19, 14, 23, 15, 150, false, p);
                }
                case "Tap" -> {
                    c.drawArc(3, 1, 14, 12, 126, 285, false, p);
                    poly(c, 7, 14, 7, 6, 8.5f, 5, 10, 6, 10, 12, 12, 10, 20, 13, 20, 18, 18, 22,
                            9, 22, 3, 15, 5, 13, 7, 15);
                }
                case "Share" -> {
                    c.drawCircle(5, 12, 3, p); c.drawCircle(18, 5, 3, p); c.drawCircle(18, 19, 3, p);
                    poly(c, 8, 10.5f, 15, 6.5f); poly(c, 8, 13.5f, 15, 17.5f);
                }
                case "Copy" -> {
                    c.drawRoundRect(4, 7, 16, 22, 1.5f, 1.5f, p);
                    poly(c, 9, 4, 9, 2, 21, 2, 21, 17, 19, 17);
                }
                case "Download" -> {
                    poly(c, 3, 16, 3, 21, 21, 21, 21, 16);
                    poly(c, 6, 10, 12, 16, 18, 10); poly(c, 12, 3, 12, 16);
                }
                case "Pause" -> { p.setStrokeWidth(3.6f); poly(c, 8, 5, 8, 19); poly(c, 16, 5, 16, 19); }
                case "Pause lock" -> {
                    p.setStrokeWidth(3.4f);
                    poly(c, 4, 5, 4, 18); poly(c, 11, 5, 11, 18);
                    p.setStrokeWidth(1.7f);
                    c.drawRoundRect(14, 14, 23, 21, 1, 1, p);
                    c.drawArc(16, 9, 21, 15, 180, 180, false, p);
                    poly(c, 16, 12, 16, 14); poly(c, 21, 12, 21, 14); poly(c, 18.5f, 17, 18.5f, 18);
                }
                case "Collapse" -> {
                    poly(c, 3, 9, 9, 9, 9, 3); poly(c, 15, 3, 15, 9, 21, 9);
                    poly(c, 3, 15, 9, 15, 9, 21); poly(c, 15, 21, 15, 15, 21, 15);
                }
                case "Lock" -> {
                    c.drawRoundRect(4, 10, 20, 22, 1.5f, 1.5f, p);
                    c.drawArc(7, 2, 17, 12, 180, 180, false, p);
                    poly(c, 7, 7, 7, 10); poly(c, 17, 7, 17, 10); poly(c, 12, 15, 12, 17);
                }
                case "Shield" -> {
                    var shield = new Path();
                    shield.moveTo(12, 2); shield.quadTo(8, 5, 3, 5); shield.lineTo(3, 11);
                    shield.quadTo(3, 18, 12, 22); shield.quadTo(21, 18, 21, 11);
                    shield.lineTo(21, 5); shield.quadTo(16, 5, 12, 2); c.drawPath(shield, p);
                }
                case "Clipboard" -> {
                    c.drawRoundRect(4, 4, 20, 22, 2, 2, p);
                    c.drawRoundRect(9, 2, 15, 6, 1, 1, p);
                }
                case "Camera" -> {
                    poly(c, 2, 7, 7, 7, 9, 4, 15, 4, 17, 7, 22, 7, 22, 20, 2, 20, 2, 7);
                    c.drawCircle(12, 13, 4, p);
                }
                case "Devices", "Screen" -> {
                    c.drawRoundRect(2, 4, 22, 17, 1.5f, 1.5f, p);
                    poly(c, 12, 17, 12, 21); poly(c, 7, 21, 17, 21);
                }
                case "Files" -> poly(c, 2, 5, 9, 5, 11, 7, 22, 7, 22, 20, 2, 20, 2, 5);
                case "Document" -> {
                    poly(c, 5, 2, 14, 2, 20, 8, 20, 22, 5, 22, 5, 2);
                    poly(c, 14, 2, 14, 8, 20, 8);
                }
                case "Upload" -> {
                    poly(c, 3, 16, 3, 21, 21, 21, 21, 16);
                    poly(c, 6, 9, 12, 3, 18, 9); poly(c, 12, 3, 12, 16);
                }
                case "Select" -> {
                    c.drawRoundRect(3, 3, 21, 21, 1.5f, 1.5f, p);
                    poly(c, 7, 12, 11, 16, 17, 8);
                }
                case "Refresh" -> {
                    c.drawArc(3, 3, 21, 21, 193, 142, false, p);
                    c.drawArc(3, 3, 21, 21, 13, 142, false, p);
                    poly(c, 21, 4, 21, 8, 17, 8); poly(c, 3, 20, 3, 16, 7, 16);
                }
                case "Refreshing" -> c.drawArc(3, 3, 21, 21, 180, 270, false, p);
                case "Keyboard" -> {
                    c.drawRoundRect(2, 5, 22, 19, 2, 2, p);
                    for (int y : new int[]{9, 12}) for (int x : new int[]{6, 10, 14, 18}) c.drawPoint(x, y, p);
                    poly(c, 8, 16, 16, 16);
                }
                case "Fit", "Fullscreen" -> {
                    poly(c, 9, 3, 3, 3, 3, 9); poly(c, 15, 3, 21, 3, 21, 9);
                    poly(c, 3, 15, 3, 21, 9, 21); poly(c, 21, 15, 21, 21, 15, 21);
                    if (name.equals("Fullscreen")) {
                        poly(c, 3, 3, 9, 9); poly(c, 21, 3, 15, 9);
                        poly(c, 3, 21, 9, 15); poly(c, 21, 21, 15, 15);
                    }
                }
                case "More", "Options" -> {
                    p.setStyle(Paint.Style.FILL);
                    if (name.equals("Options")) c.rotate(90, 12, 12);
                    for (int y : new int[]{5, 12, 19}) c.drawCircle(12, y, 1.65f, p);
                }
                case "Next" -> poly(c, 9, 6, 15, 12, 9, 18);
                case "Back" -> { poly(c, 12, 5, 5, 12, 12, 19); poly(c, 5, 12, 21, 12); }
                case "Back chevron" -> poly(c, 17, 3, 7, 12, 17, 21);
                case "Home" -> c.drawCircle(12, 12, 9.5f, p);
                case "Tasks" -> c.drawRoundRect(3, 3, 21, 21, 2, 2, p);
                case "Close" -> { poly(c, 6, 6, 18, 18); poly(c, 6, 18, 18, 6); }
                case "Receive" -> {
                    poly(c, 7, 8, 7, 4, 22, 4, 22, 20, 7, 20, 7, 16);
                    poly(c, 2, 12, 15, 12); poly(c, 11, 8, 15, 12, 11, 16);
                }
                case "System" -> {
                    c.drawRoundRect(6, 6, 18, 18, 1, 1, p); c.drawRect(9, 9, 15, 15, p);
                    for (int x : new int[]{8, 12, 16}) {
                        poly(c, x, 3, x, 6); poly(c, x, 18, x, 21);
                        poly(c, 3, x, 6, x); poly(c, 18, x, 21, x);
                    }
                }
                case "Processes" -> {
                    for (int y : new int[]{5, 12, 19}) { c.drawCircle(4, y, 1, p); poly(c, 8, y, 21, y); }
                }
                case "Network" -> {
                    c.drawCircle(12, 4, 2, p); c.drawRect(2, 16, 7, 21, p); c.drawRect(17, 16, 22, 21, p);
                    poly(c, 12, 6, 12, 11); poly(c, 5, 16, 5, 11, 19, 11, 19, 16);
                }
                case "Event logs" -> {
                    c.drawRoundRect(5, 4, 19, 22, 1, 1, p);
                    c.drawRoundRect(9, 2, 15, 6, 1, 1, p);
                    for (int y : new int[]{10, 14, 18}) poly(c, 8, y, 16, y);
                }
                case "Wake on LAN" -> { c.drawArc(3, 3, 21, 21, -48, 276, false, p); poly(c, 12, 2, 12, 11); }
                case "Tools" -> {
                    poly(c, 4, 3, 8, 7, 6, 9, 2, 5, 2, 9, 5, 12, 9, 12, 18, 21, 21, 18, 12, 9, 12, 5, 9, 2, 4, 3);
                    poly(c, 13, 8, 19, 2, 22, 5, 16, 11); poly(c, 7, 15, 2, 20, 5, 22, 10, 17);
                }
                case "Settings", "Services" -> {
                    var gear = new Path();
                    for (int i = 0; i < 32; i++) {
                        double a = Math.PI * i / 16;
                        float radius = i % 4 == 1 || i % 4 == 2 ? 10 : 8;
                        float x = 12 + radius * (float) Math.cos(a), y = 12 + radius * (float) Math.sin(a);
                        if (i == 0) gear.moveTo(x, y); else gear.lineTo(x, y);
                    }
                    gear.close(); c.drawPath(gear, p); c.drawCircle(12, 12, 3.2f, p);
                }
                default -> poly(c, 6, 2, 15, 2, 19, 6, 19, 22, 6, 22, 6, 2);
            }
            c.restore();
        }
        private void poly(Canvas c, float... xy) {
            var path = new Path(); path.moveTo(xy[0], xy[1]);
            for (int i = 2; i < xy.length; i += 2) path.lineTo(xy[i], xy[i + 1]);
            c.drawPath(path, p);
        }
    }
}
