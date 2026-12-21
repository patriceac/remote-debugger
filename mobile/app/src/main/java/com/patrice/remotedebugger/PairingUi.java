package com.patrice.remotedebugger;

import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Intent;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.text.InputFilter;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.LinearLayout;
import android.widget.TextView;

import com.google.mlkit.vision.barcode.common.Barcode;
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions;
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning;

import java.time.Instant;
import java.util.function.Consumer;

import static com.patrice.remotedebugger.MobileUi.*;

final class PairingUi {
    private enum Screen { RECEIVE, QR, CODE, INSTALLER }
    private final MainActivity activity;
    private final MobileUi ui;
    private final PhoneAccess access;
    private final Consumer<PhoneAccess.Identity> accepted;
    private final Runnable refresh;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final Runnable timer = this::tick;
    private final PairingPage view;
    final LinearLayout page;
    private PhoneAccess.Identity controller;
    private Screen screen;
    private PhonePairing attempt;
    private PhonePairing.Offer offer;
    private PhonePairing.Status match;
    private TextView countdown;
    private long nextPoll;
    private boolean visible, polling, scanning, finishing, renewing;
    private String scanned;

    PairingUi(MainActivity activity, MobileUi ui, PhoneAccess access, Consumer<PhoneAccess.Identity> accepted, Runnable refresh) {
        this.activity = activity;
        this.ui = ui;
        this.access = access;
        this.accepted = accepted;
        this.refresh = refresh;
        view = new PairingPage(ui);
        page = view.root;
    }

    boolean active() { return screen != null; }

    void visible(boolean visible) {
        this.visible = visible;
        tick();
    }

    boolean renewing() { return screen == Screen.RECEIVE && renewing; }
    void receive(boolean again) { controller = null; renewing = again; open(Screen.RECEIVE); }
    void add(PhoneAccess.Identity controller) { this.controller = controller; open(Screen.QR); }

    void close() {
        main.removeCallbacks(timer);
        var previous = attempt;
        if (previous != null && screen != Screen.INSTALLER && !finishing)
            activity.async(() -> { previous.cancel(); return null; }, ignored -> {}, ignored -> {});
        screen = null;
        attempt = null;
        offer = null;
        match = null;
        countdown = null;
        scanned = null;
        nextPoll = 0;
        polling = scanning = finishing = false;
    }

    boolean back() {
        if (finishing) return true;
        if (renewing()) {
            close();
            activity.armReceiver();
            activity.render();
        } else if (screen == Screen.RECEIVE) {
            if (match == null) return false;
            receive(false);
        } else if (screen == Screen.INSTALLER || match != null) open(Screen.QR);
        else { close(); activity.render(); }
        return true;
    }

    private void open(Screen mode) {
        close();
        screen = mode;
        PhonePairing current = attempt = new PhonePairing(access, controller, PhoneReceiveService.deviceName(activity));
        if (mode == Screen.CODE) { entry(); return; }
        header();
        view.space(55);
        view.detail("Refreshing", R.string.pair_loading);
        run(() -> switch (mode) {
            case RECEIVE -> current.start();
            case INSTALLER -> current.installer();
            default -> current.invite();
        }, ready -> {
            offer = ready;
            header();
            if (mode == Screen.RECEIVE) receiver();
            else if (mode == Screen.INSTALLER) installer();
            else invite();
            tick();
        });
    }

    private void header() {
        if (renewing()) view.header(R.string.pair_again, this::back);
        else if (screen == Screen.RECEIVE) {
            view.header(R.string.receive_support, null, ui.iconButton("Settings", activity.getString(R.string.settings), activity::settings));
        } else {
            view.header(screen == Screen.INSTALLER ? R.string.share_installer :
                    match != null ? R.string.pair_confirm : R.string.add_phone, this::back);
            if (screen != Screen.INSTALLER && match == null) {
                var tabs = ui.row();
                for (var mode : new Screen[]{ Screen.QR, Screen.CODE }) {
                    var tab = ui.column();
                    boolean selected = screen == mode;
                    var label = ui.link(mode == Screen.QR ? R.string.pair_qr : R.string.pair_enter,
                            selected ? TEXT : MUTED, () -> { if (!selected) open(mode); });
                    label.setSelected(selected);
                    tab.addView(label, new LinearLayout.LayoutParams(FILL, ui.dp(52)));
                    View line = new View(activity);
                    line.setBackgroundColor(selected ? BLUE : EDGE);
                    tab.addView(line, new LinearLayout.LayoutParams(FILL, ui.dp(2)));
                    tabs.addView(tab, new LinearLayout.LayoutParams(0, WRAP, 1));
                }
                view.space(15);
                view.body.addView(tabs, new LinearLayout.LayoutParams(FILL, WRAP));
            }
        }
    }

    private void receiver() {
        view.space(60);
        view.devices(false);
        view.space(38);
        view.title(PhoneReceiveService.deviceName(activity), 32);
        view.space(14);
        view.message(R.string.pair_read_code);
        view.space(30);
        view.digits(offer.value().substring(0, 3) + " " + offer.value().substring(3));
        view.space(14);
        countdown = view.detail("Clock", 0);
        view.pushDown();
        var or = ui.row();
        for (int i = 0; i < 2; i++) {
            var rule = new View(activity);
            rule.setBackgroundColor(MUTED);
            or.addView(rule, new LinearLayout.LayoutParams(0, ui.dp(1), 1));
            if (i == 0) {
                var text = ui.text(activity.getString(R.string.pair_or), 18, MUTED, false);
                text.setPadding(ui.dp(24), 0, ui.dp(24), 0);
                or.addView(text);
            }
        }
        or.setPadding(ui.dp(18), ui.dp(16), ui.dp(18), ui.dp(23));
        view.body.addView(or, new LinearLayout.LayoutParams(FILL, WRAP));
        view.button("Fit", R.string.pair_scan, true, this::scan);
    }

    private void scan() {
        if (scanning || finishing) return;
        var current = attempt;
        scanning = true;
        var options = new GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).enableAutoZoom().build();
        GmsBarcodeScanning.getClient(activity, options).startScan().addOnCompleteListener(result -> {
            if (attempt != current || activity.isDestroyed()) return;
            scanning = false;
            if (match != null) return;
            if (result.isSuccessful()) scanned = result.getResult().getRawValue();
            if (!result.isCanceled() && scanned == null) activity.toast(activity.getString(R.string.pair_scanner_error));
            tick();
        });
    }

    private void invite() {
        view.space(38);
        view.message(R.string.pair_scan_other);
        view.space(34);
        view.qr(offer.value(), R.string.pair_qr);
        view.space(19);
        countdown = view.detail("Clock", 0);
        shareOption();
    }

    private void shareOption() {
        view.pushDown();
        view.space(22);
        ui.divider(view.body);
        view.choice(BLUE, "Download", R.string.share_installer, R.string.pair_missing_app, () -> open(Screen.INSTALLER));
    }

    private void entry() {
        header();
        view.space(38);
        view.message(R.string.pair_ask_code);
        view.space(26);
        var input = activity.field(activity.getString(R.string.pairing_code_hint), InputType.TYPE_CLASS_NUMBER);
        input.setFilters(new InputFilter[] { new InputFilter.LengthFilter(6) });
        input.setGravity(Gravity.CENTER);
        input.setMinHeight(ui.dp(62));
        input.setTextColor(TEXT);
        input.setHintTextColor(MUTED);
        input.setTextSize(22);
        input.setSaveEnabled(false);
        input.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
        input.setImeOptions(EditorInfo.IME_ACTION_DONE | EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING);
        input.setBackground(ui.shape(BAR, MUTED, 7));
        view.body.addView(input, new LinearLayout.LayoutParams(FILL, WRAP));
        view.space(18);
        var submit = ui.button(activity.getString(R.string.pair_continue), () -> {
            String code = MainActivity.value(input);
            if (!code.matches("[0-9]{6}")) { input.setError(activity.getString(R.string.pairing_code_hint)); return; }
            activity.getSystemService(InputMethodManager.class).hideSoftInputFromWindow(input.getWindowToken(), 0);
            input.setEnabled(false);
            header();
            view.space(45);
            view.detail("Refreshing", R.string.pair_loading);
            var current = attempt;
            run(() -> { current.claim(code); return current.poll(); }, this::status);
        });
        submit.setMinHeight(ui.dp(54));
        submit.setTextColor(BACK);
        submit.setBackground(ui.shape(BLUE, 0, 12));
        input.setOnEditorActionListener((v, action, event) -> action == EditorInfo.IME_ACTION_DONE && submit.performClick());
        view.body.addView(submit, new LinearLayout.LayoutParams(FILL, WRAP));
        shareOption();
    }

    private void installer() {
        view.space(33);
        view.icon("Download", BLUE, 50);
        view.space(12);
        view.title(activity.getString(R.string.pair_android), 22);
        view.space(16);
        view.message(R.string.pair_camera);
        view.space(26);
        view.qr(offer.value(), R.string.share_installer);
        view.space(17);
        countdown = view.detail("Clock", 0);
        view.space(19);
        view.detail(null, R.string.pair_download_only);
        view.button("Share", R.string.pair_share, true, () -> {
            if (!valid()) return;
            var intent = new Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, offer.value());
            activity.startActivity(Intent.createChooser(intent, activity.getString(R.string.share_installer)));
        });
        view.button("Copy", R.string.pair_copy, false, () -> {
            if (!valid()) return;
            activity.getSystemService(ClipboardManager.class).setPrimaryClip(
                    ClipData.newPlainText(activity.getString(R.string.share_installer), offer.value()));
        });
    }

    private void confirm() {
        header();
        boolean receiver = screen == Screen.RECEIVE;
        view.space(64);
        if (receiver) {
            view.devices(true);
            view.space(24);
            view.detail(null, R.string.pair_request);
            view.space(8);
        } else {
            view.icon("Phone", BLUE, 76);
            view.space(14);
        }
        view.title(match.name(), receiver ? 32 : 27);
        if (!receiver) {
            view.space(7);
            view.detail(null, R.string.pair_role);
        }
        view.space(receiver ? 12 : 32);
        view.message(receiver ? R.string.pair_compare : R.string.pair_check);
        view.space(26);
        view.digits(match.digits());
        if (receiver) {
            view.space(21);
            view.detail("Refreshing", R.string.pair_wait);
            view.pushDown();
        }
        view.space(28);
        view.detail("Lock", receiver ? R.string.pair_not_sharing : R.string.pair_no_capture);
        if (receiver) {
            view.space(25);
            view.button(null, R.string.cancel, false, this::back);
        } else {
            view.button(null, R.string.pair_confirm, true, this::approve);
            view.footer.addView(ui.link(R.string.cancel, BLUE, this::back), new LinearLayout.LayoutParams(FILL, ui.dp(56)));
        }
    }

    private void approve() {
        if (finishing || match == null || !valid()) return;
        var current = attempt;
        var confirmed = match;
        finishing = true;
        view.footer.removeAllViews();
        view.detail("Refreshing", R.string.pair_loading);
        run(() -> { current.approve(confirmed); return confirmed.name(); }, name -> {
            close();
            activity.render();
            activity.toast(activity.getString(R.string.pair_done, name));
            refresh.run();
        });
    }

    // One foreground request at a time. Never use an expired QR, installer link or comparison code.
    private void tick() {
        main.removeCallbacks(timer);
        if (!visible || attempt == null || finishing || scanning || (offer == null && match == null)) return;
        if (!valid()) return;
        main.postDelayed(timer, 1000);
        if (polling || screen == Screen.INSTALLER || (match != null && controller != null)) return;
        if (scanned == null && SystemClock.elapsedRealtime() < nextPoll) return;
        var current = attempt;
        String qr = scanned;
        scanned = null;
        polling = true;
        run(() -> {
            if (qr != null) current.scan(qr);
            return current.poll();
        }, this::status);
    }

    private boolean valid() {
        long left = (match != null ? match.expiresUnix() : offer.expiresUnix()) - Instant.now().getEpochSecond();
        if (left <= 0) { fail(R.string.pair_expired); return false; }
        if (countdown != null) countdown.setText(switch (screen) {
            case INSTALLER -> activity.getString(R.string.pair_download_expires, (left + 59) / 60);
            case RECEIVE -> activity.getString(R.string.pair_expires, left / 60, left % 60);
            default -> activity.getString(R.string.pair_qr_expires, left / 60, left % 60);
        });
        return true;
    }

    private void status(PhonePairing.Status state) {
        polling = false;
        nextPoll = SystemClock.elapsedRealtime() + 1800;
        if (state.state().equals("approved") && screen == Screen.RECEIVE) {
            var current = attempt;
            finishing = true;
            view.footer.removeAllViews();
            run(() -> current.accept(state), accepted);
        } else if (state.state().equals("matched") && match == null) {
            match = state;
            countdown = null;
            confirm();
            tick();
        } else if (offer == null && match == null) fail(R.string.pair_invalid);
    }

    private <T> void run(MainActivity.Work<T> work, Consumer<T> success) {
        var current = attempt;
        activity.async(work, result -> {
            if (current == attempt) success.accept(result);
        }, error -> {
            if (current != attempt) return;
            fail(error instanceof PhonePairing.Failure failure ? switch (failure.code()) {
                case 400, 404, 409, 410 -> R.string.pair_invalid;
                case 429 -> R.string.pair_limit;
                default -> R.string.pair_failed;
            } : R.string.pair_failed);
        });
    }

    private void fail(int error) {
        Screen failed = screen;
        close();
        screen = failed;
        header();
        view.space(48);
        view.message(error);
        view.space(24);
        view.body.addView(ui.button(activity.getString(R.string.files_retry), () -> open(failed)));
        if (screen == Screen.QR || screen == Screen.CODE) shareOption();
    }
}
