package com.patrice.remotedebugger;

import android.animation.ValueAnimator;
import android.content.Context;
import android.content.res.ColorStateList;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.animation.Animation;
import android.view.animation.LinearInterpolator;
import android.view.animation.RotateAnimation;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import java.util.function.Consumer;

final class MobileUi {
    static final int BACK = 0xff101217, BAR = 0xff191d25, EDGE = 0xff303744, TEXT = 0xffedf1f7;
    static final int MUTED = 0xffa6b4c8, BLUE = 0xff7eb6ff, GREEN = 0xff64d9ad;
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
        return iconButton(name, description, size, view -> click.run());
    }

    private View iconButton(String name, String description, int size, Consumer<View> click) {
        var container = new android.widget.FrameLayout(context);
        var icon = new Icon(name, TEXT);
        container.addView(icon, new android.widget.FrameLayout.LayoutParams(dp(size), dp(size), Gravity.CENTER));
        container.setContentDescription(description);
        action(container, () -> click.accept(container));
        return container;
    }

    LinearLayout phoneNavigation(Consumer<String> navigate, Runnable exitFullScreen) {
        var bar = row();
        bar.setBackgroundColor(BACK);
        bar.addView(iconButton("Back chevron", context.getString(R.string.back), 20, () -> navigate.accept("back")), new LinearLayout.LayoutParams(0, FILL, 1));
        bar.addView(iconButton("Home", context.getString(R.string.home), 20, () -> navigate.accept("home")), new LinearLayout.LayoutParams(0, FILL, 1));
        var tasks = iconButton("Tasks", context.getString(R.string.tasks), 20, () -> navigate.accept("overview"));
        tasks.setOnLongClickListener(view -> { exitFullScreen.run(); return true; });
        bar.addView(tasks, new LinearLayout.LayoutParams(0, FILL, 1));
        return bar;
    }

    View icon(String name, int color) { return new Icon(name, color); }

    View receiveButton(Runnable click) {
        var result = row();
        result.setGravity(Gravity.CENTER);
        result.setMinimumHeight(dp(42));
        result.setBackground(shape(BACK, BLUE, 8));
        result.addView(icon("Receive", BLUE), new LinearLayout.LayoutParams(dp(23), dp(23)));
        var label = new LinearLayout.LayoutParams(WRAP, WRAP); label.leftMargin = dp(10);
        result.addView(text(context.getString(R.string.receive_support), 16, BLUE, true), label);
        result.setContentDescription(context.getString(R.string.receive_support));
        action(result, click);
        return result;
    }

    View nav(String icon, String name, boolean active, Runnable click) {
        var layout = column(); layout.setGravity(Gravity.CENTER);
        var pill = new android.widget.FrameLayout(context);
        if (active) pill.setBackground(shape(BLUE, 0, 20));
        var glyph = new Icon(icon, active ? BACK : TEXT);
        pill.addView(glyph, new android.widget.FrameLayout.LayoutParams(dp(24), dp(24), Gravity.CENTER));
        layout.addView(pill, new LinearLayout.LayoutParams(dp(64), dp(30)));
        TextView label = text(name, 13, active ? BLUE : TEXT, active);
        label.setGravity(Gravity.CENTER);
        var labelParams = new LinearLayout.LayoutParams(FILL, WRAP); labelParams.topMargin = dp(4);
        layout.addView(label, labelParams);
        layout.setSelected(active);
        layout.setContentDescription(name);
        action(layout, click);
        return layout;
    }

    View toolbar(String icon, String name, Runnable click) {
        var layout = column(); layout.setGravity(Gravity.CENTER);
        layout.addView(new Icon(icon, TEXT), new LinearLayout.LayoutParams(dp(22), dp(22)));
        TextView value = text(name, 13, TEXT, false);
        var spec = new LinearLayout.LayoutParams(WRAP, WRAP); spec.topMargin = dp(4);
        layout.addView(value, spec);
        layout.setContentDescription(name);
        action(layout, click);
        return layout;
    }

    void item(LinearLayout target, String icon, String label, String detail, Runnable click) {
        item(target, icon, label, detail, click, null);
    }

    void item(LinearLayout target, String icon, String label, String detail, Runnable click, Consumer<View> more) {
        var row = row();
        row.setMinimumHeight(dp(detail == null ? 48 : 65));
        row.setPadding(dp(6), dp(8), dp(4), dp(8));
        row.addView(new Icon(icon, TEXT), new LinearLayout.LayoutParams(dp(26), dp(26)));
        var words = column();
        words.addView(text(label, 18, TEXT, true));
        if (detail != null) {
            space(words, 4);
            words.addView(text(detail, 15, MUTED, false));
        }
        var params = new LinearLayout.LayoutParams(0, WRAP, 1); params.setMargins(dp(20), 0, dp(8), 0);
        row.addView(words, params);
        if (more == null) row.addView(new Icon("Next", MUTED), new LinearLayout.LayoutParams(dp(20), dp(20)));
        else row.addView(iconButton("More", context.getString(R.string.actions_for_device, label), 20, more), new LinearLayout.LayoutParams(dp(48), dp(48)));
        row.setContentDescription(detail == null ? label : label + ", " + detail);
        action(row, click);
        target.addView(row, new LinearLayout.LayoutParams(FILL, WRAP));
        divider(target);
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

    private void action(View view, Runnable click) {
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
                case "Devices", "Screen" -> {
                    c.drawRoundRect(2, 4, 22, 17, 1.5f, 1.5f, p);
                    poly(c, 12, 17, 12, 21); poly(c, 7, 21, 17, 21);
                }
                case "Files" -> poly(c, 2, 5, 9, 5, 11, 7, 22, 7, 22, 20, 2, 20, 2, 5);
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
                case "Fit" -> {
                    poly(c, 9, 3, 3, 3, 3, 9); poly(c, 15, 3, 21, 3, 21, 9);
                    poly(c, 3, 15, 3, 21, 9, 21); poly(c, 21, 15, 21, 21, 15, 21);
                }
                case "More" -> { for (int y : new int[]{5, 12, 19}) c.drawCircle(12, y, 0.9f, p); }
                case "Next" -> poly(c, 9, 6, 15, 12, 9, 18);
                case "Back" -> { poly(c, 12, 5, 5, 12, 12, 19); poly(c, 5, 12, 21, 12); }
                case "Back chevron" -> poly(c, 17, 3, 7, 12, 17, 21);
                case "Home" -> c.drawCircle(12, 12, 9.5f, p);
                case "Tasks" -> c.drawRoundRect(3, 3, 21, 21, 2, 2, p);
                case "Close" -> { poly(c, 6, 6, 18, 18); poly(c, 6, 18, 18, 6); }
                case "Receive" -> {
                    poly(c, 3, 13, 3, 20, 21, 20, 21, 13);
                    poly(c, 12, 3, 12, 15); poly(c, 7, 10, 12, 15, 17, 10);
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
