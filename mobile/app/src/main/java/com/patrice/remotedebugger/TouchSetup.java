package com.patrice.remotedebugger;

import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.Dialog;
import android.content.ActivityNotFoundException;
import android.content.ComponentName;
import android.content.Intent;
import android.content.SharedPreferences;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.LayerDrawable;
import android.provider.Settings;
import android.text.SpannableString;
import android.text.style.StyleSpan;
import android.view.Gravity;
import android.view.View;
import android.view.Window;
import android.view.WindowManager;
import android.view.accessibility.AccessibilityManager;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ScrollView;

import static com.patrice.remotedebugger.MobileUi.*;

final class TouchSetup {
    static final int SETTINGS_REQUEST = 7;
    private static final String SEEN = "touchSetupSeen", REQUESTED = "touchSetupRequested";
    private static final int SURFACE = 0xff1b232d, STROKE = 0xff74808d, ACCENT = 0xff16e7cf, ACTION = 0xff79caf7;
    private final MainActivity activity;
    private final MobileUi ui;
    private final SharedPreferences preferences;
    private boolean offered, returning;
    private Dialog dialog;

    TouchSetup(MainActivity activity, MobileUi ui, SharedPreferences preferences) {
        this.activity = activity;
        this.ui = ui;
        this.preferences = preferences;
    }

    void startVisit() { offered = false; }
    void settingsReturned() { returning = true; }

    static boolean shouldOffer(boolean seen, boolean receiver, boolean enabled) {
        return !enabled && (!seen || receiver);
    }

    void resume(boolean defer) {
        boolean enabled = enabled();
        if (enabled && !preferences.getBoolean(REQUESTED, false))
            preferences.edit().putBoolean(SEEN, true).putBoolean(REQUESTED, true).apply();
        boolean receiver = preferences.getBoolean("receiveSupportEnabled", false) || preferences.getBoolean(REQUESTED, false);
        if (returning) {
            returning = false;
            show(enabled);
        } else if (!defer && !offered && shouldOffer(preferences.getBoolean(SEEN, false), receiver, enabled)) {
            show(false);
        }
    }

    void open() { show(enabled()); }

    private boolean enabled() {
        var target = new ComponentName(activity, PhoneTouch.class);
        var manager = activity.getSystemService(AccessibilityManager.class);
        return manager.getEnabledAccessibilityServiceList(AccessibilityServiceInfo.FEEDBACK_ALL_MASK).stream()
                .anyMatch(info -> target.equals(ComponentName.unflattenFromString(info.getId())));
    }

    private void show(boolean enabled) {
        dismiss();
        offered = true;
        preferences.edit().putBoolean(SEEN, true).apply();
        dialog = new Dialog(activity);
        dialog.requestWindowFeature(Window.FEATURE_NO_TITLE);
        dialog.setCanceledOnTouchOutside(false);

        var surface = new FrameLayout(activity);
        surface.setBackground(ui.shape(SURFACE, STROKE, 12));
        surface.setClipToOutline(true);
        var stripe = new LayerDrawable(new ColorDrawable[]{new ColorDrawable(ACCENT)});
        stripe.setLayerWidth(0, ui.dp(5));
        stripe.setLayerGravity(0, Gravity.START | Gravity.FILL_VERTICAL);
        surface.setForeground(stripe);
        var scroll = new ScrollView(activity);
        surface.addView(scroll, new FrameLayout.LayoutParams(FILL, WRAP));
        var content = ui.column();
        content.setPadding(ui.dp(23), ui.dp(20), ui.dp(18), ui.dp(enabled ? 22 : 13));
        scroll.addView(content, new ScrollView.LayoutParams(FILL, WRAP));

        var header = ui.row();
        var icon = ui.icon("Devices", TEXT);
        if (enabled) {
            var check = ui.text("✓", 19, SURFACE, true);
            check.setGravity(Gravity.CENTER);
            check.setBackground(ui.shape(0xff62ee78, 0, 20));
            check.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
            icon = check;
        }
        header.addView(icon, new LinearLayout.LayoutParams(ui.dp(29), ui.dp(29)));
        var title = ui.text(activity.getString(enabled ? R.string.touch_control_on : R.string.set_up_touch_control), 21, TEXT, true);
        title.setTypeface(Typeface.DEFAULT, Typeface.BOLD);
        title.setAccessibilityHeading(true);
        var titleSpec = new LinearLayout.LayoutParams(0, WRAP, 1);
        titleSpec.leftMargin = ui.dp(17);
        header.addView(title, titleSpec);
        content.addView(header, new LinearLayout.LayoutParams(FILL, WRAP));
        ui.space(content, 13);
        paragraph(content, activity.getString(enabled ? R.string.touch_control_confirmed : R.string.touch_control_intro));
        if (!enabled) {
            ui.space(content, 13);
            String service = activity.getString(R.string.receive_touch);
            String instruction = activity.getString(R.string.touch_control_instruction, service);
            var emphasis = new SpannableString(instruction);
            int start = instruction.indexOf(service);
            emphasis.setSpan(new StyleSpan(Typeface.BOLD), start, start + service.length(), SpannableString.SPAN_EXCLUSIVE_EXCLUSIVE);
            paragraph(content, emphasis);
        }
        ui.space(content, enabled ? 20 : 19);
        var primary = ui.button(activity.getString(enabled ? R.string.done : R.string.open_accessibility), enabled ? this::dismiss : this::openSettings);
        primary.setMinimumHeight(ui.dp(42));
        primary.setTextColor(ACTION);
        primary.setBackground(ui.shape(SURFACE, ACTION, 8));
        content.addView(primary, new LinearLayout.LayoutParams(FILL, WRAP));
        if (!enabled) {
            ui.space(content, 4);
            var later = ui.button(activity.getString(R.string.later), this::dismiss);
            later.setTextColor(ACTION);
            later.setBackground(null);
            content.addView(later, new LinearLayout.LayoutParams(FILL, WRAP));
        }

        dialog.setContentView(surface);
        dialog.show();
        var window = dialog.getWindow();
        var bounds = activity.getWindowManager().getCurrentWindowMetrics().getBounds();
        window.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
        window.addFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND);
        window.setDimAmount(.42f);
        window.setLayout(Math.min(ui.dp(440), Math.round(bounds.width() * .875f)), WRAP);
        window.setGravity(Gravity.CENTER);
        var position = window.getAttributes();
        position.y = bounds.height() > ui.dp(600) ? Math.round(bounds.height() * (enabled ? .11f : .14f)) : 0;
        window.setAttributes(position);
    }

    private void paragraph(LinearLayout content, CharSequence words) {
        var paragraph = ui.text("", 16, TEXT, false);
        paragraph.setText(words);
        paragraph.setPadding(ui.dp(4), 0, ui.dp(4), 0);
        content.addView(paragraph, new LinearLayout.LayoutParams(FILL, WRAP));
    }

    private void openSettings() {
        try {
            activity.startActivityForResult(new Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS), SETTINGS_REQUEST);
            preferences.edit().putBoolean(REQUESTED, true).apply();
            dismiss();
        } catch (ActivityNotFoundException unavailable) {
            activity.toast(activity.getString(R.string.accessibility_settings_hint));
        }
    }

    void dismiss() {
        if (dialog != null) { dialog.dismiss(); dialog = null; }
    }
}
