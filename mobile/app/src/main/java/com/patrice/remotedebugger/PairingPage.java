package com.patrice.remotedebugger;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.graphics.Typeface;
import android.text.Layout;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import com.google.zxing.BarcodeFormat;
import com.google.zxing.WriterException;
import com.google.zxing.qrcode.QRCodeWriter;

import static com.patrice.remotedebugger.MobileUi.*;

/** Shared layout for both ends of pairing. Buttons stay accessible on short displays. */
final class PairingPage {
    private final MobileUi ui;
    private final Context context;
    final LinearLayout root, body, footer;
    private final ScrollView scroll;
    private final boolean compact;

    PairingPage(MobileUi ui) {
        this.ui = ui;
        context = ui.context;
        compact = context.getResources().getConfiguration().screenHeightDp < 680;
        root = ui.column();
        body = ui.column();
        body.setGravity(Gravity.CENTER_HORIZONTAL);
        body.setPadding(ui.dp(16), 0, ui.dp(16), ui.dp(12));
        scroll = new ScrollView(context);
        scroll.setFillViewport(true);
        scroll.addView(body, new ScrollView.LayoutParams(FILL, WRAP));
        root.addView(scroll, new LinearLayout.LayoutParams(FILL, 0, 1));
        footer = ui.column();
        footer.setPadding(ui.dp(14), ui.dp(8), ui.dp(14), ui.dp(13));
        root.addView(footer);
    }

    void header(int title, Runnable back, View... actions) {
        if (root.getChildCount() == 3) root.removeViewAt(0);
        root.addView(ui.pageHeader(context.getString(title), back, actions), 0);
        body.removeAllViews();
        footer.removeAllViews();
        scroll.scrollTo(0, 0);
    }

    void space(int height) { ui.space(body, compact ? height / 2 : height); }

    void icon(String name, int tint, int size) {
        body.addView(ui.icon(name, tint), new LinearLayout.LayoutParams(ui.dp(size), ui.dp(size)));
    }

    void devices(boolean phones) {
        var devices = new ImageView(context);
        devices.setImageResource(phones ? R.drawable.ic_pair_phones : R.drawable.ic_receive_connection);
        devices.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        body.addView(devices, new LinearLayout.LayoutParams(ui.dp(phones ? 150 : 202), ui.dp(phones ? 72 : 85)));
    }

    TextView title(String value, int size) {
        var title = ui.text(value, size, TEXT, true);
        title.setGravity(Gravity.CENTER);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        title.setAccessibilityHeading(true);
        body.addView(title);
        return title;
    }

    void message(int id) {
        var text = ui.text(context.getString(id), 20, TEXT, false);
        text.setGravity(Gravity.CENTER);
        text.setBreakStrategy(Layout.BREAK_STRATEGY_BALANCED);
        text.setLineSpacing(ui.dp(2), 1);
        text.setMaxWidth(ui.dp(325));
        body.addView(text);
    }

    void digits(String value) {
        var text = ui.text(value, 73, TEXT, true);
        text.setTypeface(Typeface.create("sans-serif-black", Typeface.NORMAL));
        text.setGravity(Gravity.CENTER);
        text.setMaxLines(1);
        if (value.length() == 4) text.setLetterSpacing(.10f);
        float size = Math.min(73f, (context.getResources().getConfiguration().screenWidthDp - 44) / 3.75f);
        text.setTextSize(TypedValue.COMPLEX_UNIT_DIP, size);
        text.setContentDescription(String.join(" ", value.replace(" ", "").split("")));
        body.addView(text, new LinearLayout.LayoutParams(FILL, ui.dp(92)));
    }

    TextView detail(String icon, int id) {
        var row = ui.row();
        row.setGravity(Gravity.CENTER);
        if (icon != null) {
            var glyph = icon.equals("Refreshing") ? ui.refreshButton(true, null) : ui.icon(icon, MUTED);
            row.addView(glyph, new LinearLayout.LayoutParams(ui.dp(25), ui.dp(25)));
            row.addView(new View(context), new LinearLayout.LayoutParams(ui.dp(12), 1));
        }
        var label = ui.text(id == 0 ? "" : context.getString(id), 17, MUTED, false);
        label.setGravity(Gravity.CENTER);
        row.addView(label);
        body.addView(row);
        return label;
    }

    void choice(int iconColor, String icon, int title, int hint, Runnable click) {
        var row = ui.row();
        row.setMinimumHeight(ui.dp(74));
        row.setPadding(ui.dp(10), ui.dp(9), ui.dp(4), ui.dp(9));
        row.addView(ui.icon(icon, iconColor), new LinearLayout.LayoutParams(ui.dp(27), ui.dp(27)));
        var words = ui.column();
        words.addView(ui.text(context.getString(title), 18, TEXT, true));
        ui.space(words, 3);
        words.addView(ui.text(context.getString(hint), 16, MUTED, false));
        var spec = new LinearLayout.LayoutParams(0, WRAP, 1);
        spec.setMargins(ui.dp(18), 0, ui.dp(6), 0);
        row.addView(words, spec);
        row.addView(ui.icon("Next", TEXT), new LinearLayout.LayoutParams(ui.dp(22), ui.dp(22)));
        ui.action(row, click);
        body.addView(row, new LinearLayout.LayoutParams(FILL, WRAP));
    }

    void pushDown() { body.addView(new View(context), new LinearLayout.LayoutParams(1, 0, 1)); }

    View button(String icon, int label, boolean primary, Runnable click) {
        var row = ui.row();
        row.setGravity(Gravity.CENTER);
        row.setMinimumHeight(ui.dp(56));
        row.setPadding(ui.dp(10), ui.dp(8), ui.dp(10), ui.dp(8));
        boolean link = label == R.string.pair_copy;
        int ink = link ? BLUE : primary ? BACK : TEXT;
        if (!link) row.setBackground(ui.shape(primary ? BLUE : BACK, primary ? 0 : MUTED, 12));
        if (icon != null) {
            row.addView(ui.icon(icon, ink), new LinearLayout.LayoutParams(ui.dp(26), ui.dp(26)));
            row.addView(new View(context), new LinearLayout.LayoutParams(ui.dp(15), 1));
        }
        String text = context.getString(label);
        var title = ui.text(text, 19, ink, true);
        title.setGravity(Gravity.CENTER);
        if (primary) title.setTypeface(Typeface.DEFAULT_BOLD);
        row.addView(title);
        row.setContentDescription(text);
        ui.action(row, click);
        footer.addView(row, new LinearLayout.LayoutParams(FILL, WRAP));
        return row;
    }

    void qr(String value, int description) {
        var image = new ImageView(context);
        int size = ui.dp(Math.max(100, Math.min(244, context.getResources().getConfiguration().screenWidthDp - 44)));
        image.setImageBitmap(qrBitmap(value, size));
        image.setContentDescription(context.getString(description));
        body.addView(image, new LinearLayout.LayoutParams(size, size));
    }

    static Bitmap qrBitmap(String value, int size) {
        try {
            var matrix = new QRCodeWriter().encode(value, BarcodeFormat.QR_CODE, size, size);
            size = matrix.getWidth();
            int[] pixels = new int[size * size];
            for (int y = 0; y < size; y++) for (int x = 0; x < size; x++)
                pixels[y * size + x] = matrix.get(x, y) ? Color.BLACK : Color.WHITE;
            return Bitmap.createBitmap(pixels, size, size, Bitmap.Config.ARGB_8888);
        } catch (WriterException error) { throw new IllegalArgumentException(error); }
    }

    void paired(MainActivity activity, boolean touch) {
        space(54);
        icon("Paired", GREEN, 101);
        space(12);
        title(context.getString(R.string.pair_success), 30);
        space(9);
        detail(null, R.string.pair_not_sharing);
        space(42);
        ui.divider(body);
        choice(TEXT, "Bell", R.string.notifications, R.string.pair_permission_needed, activity::enableReceiver);
        ui.divider(body);
        choice(TEXT, "Tap", R.string.touch_control, touch ? R.string.on : R.string.pair_optional, activity::openTouchSetup);
        ui.divider(body);
        button(null, R.string.allow_notifications, true, activity::enableReceiver);
    }
}
