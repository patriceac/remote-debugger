package com.patrice.remotedebugger;

import android.app.Dialog;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.text.InputFilter;
import android.text.InputType;
import android.text.TextUtils;
import android.view.Gravity;
import android.view.View;
import android.view.WindowManager;
import android.view.inputmethod.EditorInfo;
import android.widget.LinearLayout;
import android.widget.ScrollView;

import java.util.Arrays;
import java.util.function.Consumer;

import static com.patrice.remotedebugger.MobileUi.*;

final class ControllerActivation {
    static Dialog create(MainActivity activity, MobileUi ui, PhoneAccess access, byte[] setup,
                         Runnable skipped, Consumer<PhoneAccess.Identity> accepted) {
        var dialog = new Dialog(activity);
        dialog.setCancelable(false);
        var surface = new ScrollView(activity);
        surface.setBackground(ui.shape(BAR, EDGE, 13));
        surface.setClipToOutline(true);
        var content = ui.column();
        content.setPadding(ui.dp(24), ui.dp(22), ui.dp(24), ui.dp(19));
        content.setFocusableInTouchMode(true);
        content.requestFocus();
        surface.addView(content, new ScrollView.LayoutParams(FILL, WRAP));
        var title = ui.text(activity.getString(R.string.activate_control), 26, TEXT, true);
        title.setAccessibilityHeading(true);
        content.addView(title);
        ui.space(content, 14);
        content.addView(ui.text(activity.getString(R.string.activation_message), 17, TEXT, false));
        ui.space(content, 26);

        var passphrase = activity.field(activity.getString(R.string.activation_passphrase),
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        passphrase.setSaveEnabled(false);
        passphrase.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
        passphrase.setFilters(new InputFilter[] { new InputFilter.LengthFilter(1024) });
        passphrase.setImeOptions(EditorInfo.IME_ACTION_DONE | EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING);
        passphrase.setTextColor(TEXT);
        passphrase.setHintTextColor(MUTED);
        passphrase.setPadding(ui.dp(16), 0, ui.dp(16), 0);
        passphrase.setGravity(Gravity.CENTER_VERTICAL);
        passphrase.setBackground(ui.shape(BAR, MUTED, 7));
        passphrase.setMinHeight(ui.dp(56));
        content.addView(passphrase, new LinearLayout.LayoutParams(FILL, WRAP));
        var error = ui.text("", 14, 0xffff6d72, false);
        error.setVisibility(View.GONE);
        error.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        error.setPadding(0, ui.dp(8), 0, 0);
        content.addView(error);
        ui.space(content, 25);

        var activate = ui.button(activity.getString(R.string.activate), () -> {});
        activate.setMinimumHeight(ui.dp(50));
        activate.setTextColor(BACK);
        activate.setBackground(ui.shape(BLUE, 0, 9));
        content.addView(activate, new LinearLayout.LayoutParams(FILL, WRAP));
        ui.space(content, 13);
        var receive = ui.button(activity.getString(R.string.continue_receive_only), () -> {
            passphrase.getText().clear();
            skipped.run();
            dialog.dismiss();
        });
        receive.setMinimumHeight(ui.dp(48));
        receive.setBackground(null);
        content.addView(receive, new LinearLayout.LayoutParams(FILL, WRAP));

        activate.setOnClickListener(view -> {
            var input = passphrase.getText();
            if (input.length() == 0) { passphrase.requestFocus(); return; }
            char[] secret = new char[input.length()];
            TextUtils.getChars(input, 0, input.length(), secret, 0);
            input.clear();
            activate.setEnabled(false);
            receive.setEnabled(false);
            passphrase.setEnabled(false);
            error.setVisibility(View.GONE);
            activity.async(() -> {
                try { return access.activate(setup, secret); }
                finally { Arrays.fill(secret, '\0'); }
            }, identity -> {
                dialog.dismiss();
                accepted.accept(identity);
            }, problem -> {
                error.setText(R.string.activation_failed);
                error.setVisibility(View.VISIBLE);
                activate.setEnabled(true);
                receive.setEnabled(true);
                passphrase.setEnabled(true);
            });
        });
        passphrase.setOnEditorActionListener((view, action, event) ->
                action == EditorInfo.IME_ACTION_DONE && activate.performClick());

        dialog.setContentView(surface);
        dialog.setOnShowListener(ignored -> {
            var window = dialog.getWindow();
            var bounds = activity.getWindowManager().getCurrentWindowMetrics().getBounds();
            window.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
            window.setLayout(Math.min(ui.dp(400), Math.round(bounds.width() * .90f)), WRAP);
            window.setGravity(Gravity.CENTER);
            window.setDimAmount(.42f);
            window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE |
                    WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_HIDDEN);
        });
        return dialog;
    }
}
