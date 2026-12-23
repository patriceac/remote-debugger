package com.patrice.remotedebugger;

import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.net.Uri;

import static com.patrice.remotedebugger.ChatGptTask.Mode;
import static com.patrice.remotedebugger.MobileUi.*;

final class ChatGptAccount {
    private final MainActivity app;
    private final MobileUi ui;
    private final ChatGptAuth auth;
    private final SharedPreferences preferences;
    private final Runnable changed;
    private boolean pending;
    private MobileUi.Sheet current;

    ChatGptAccount(MainActivity activity, MobileUi ui, ChatGptAuth auth, Runnable changed) {
        this.app = activity;
        this.ui = ui;
        this.auth = auth;
        preferences = app.getSharedPreferences("preferences", Context.MODE_PRIVATE);
        this.changed = changed;
    }

    boolean pending() { return pending; }

    Mode mode(boolean canControl) {
        if (!canControl) return Mode.VIEW;
        return switch (preferences.getString("chatgpt-mode", Mode.AUTO.name())) {
            case "VIEW" -> Mode.VIEW;
            case "AUTO" -> Mode.AUTO;
            default -> Mode.ASK;
        };
    }

    private String modeLabel(Mode choice) {
        return app.getString(switch (choice) {
            case ASK -> R.string.chatgpt_ask;
            case AUTO -> R.string.chatgpt_auto;
            case VIEW -> R.string.view_only;
        });
    }

    void show() { show(true); }

    void show(boolean canControl) {
        var sheet = sheet(R.string.chatgpt);
        if (canControl) {
            ui.item(sheet.content, "Settings", app.getString(R.string.chatgpt_modes), modeLabel(mode(true)), this::chooseMode);
        } else {
            sheet.content.addView(ui.option("Settings", modeLabel(Mode.VIEW),
                    app.getString(R.string.chatgpt_view_locked), TEXT, null, null));
        }
        if (pending) {
            detail(sheet, R.string.chatgpt_account_waiting);
            sheet.add("Close", R.string.cancel, RED, this::cancel);
        } else if (auth.signedIn()) {
            sheet.content.addView(ui.option(null, auth.account(), app.getString(R.string.chatgpt_plan), TEXT, null, null));
            detail(sheet, R.string.chatgpt_account_sharing);
            sheet.add("Clock", R.string.chatgpt_usage, this::usage);
            sheet.add("Refresh", R.string.chatgpt_account_choose, this::connect);
            sheet.add("Close", R.string.chatgpt_account_sign_out, RED, this::signOut);
        } else {
            String account = auth.account();
            if (account.isEmpty()) detail(sheet, R.string.chatgpt_account_plan);
            else sheet.content.addView(ui.option(null, account, app.getString(R.string.chatgpt_denied), TEXT, null, null));
            detail(sheet, R.string.chatgpt_account_sharing);
            sheet.content.addView(ui.button(app.getString(R.string.chatgpt_connect), () -> {
                sheet.dismiss();
                connect();
            }));
            if (!account.isEmpty()) sheet.add("Close", R.string.chatgpt_account_sign_out, RED, this::signOut);
        }
        sheet.show();
    }

    private void chooseMode() {
        var menu = sheet(R.string.chatgpt_modes);
        option(menu, Mode.VIEW, R.string.chatgpt_view_hint);
        option(menu, Mode.ASK, R.string.chatgpt_ask_hint);
        option(menu, Mode.AUTO, R.string.chatgpt_auto_hint);
        menu.show();
    }

    private void option(MobileUi.Sheet menu, Mode choice, int description) {
        boolean selected = choice == mode(true);
        menu.content.addView(ui.option(null, modeLabel(choice), app.getString(description), selected ? BLUE : TEXT,
                selected ? ui.icon("Select", BLUE) : null, () -> {
                    preferences.edit().putString("chatgpt-mode", choice.name()).apply();
                    menu.dismiss();
                }));
    }

    void connect() {
        if (pending) return;
        String[] accounts = auth.accounts();
        if (accounts.length == 0) { start(-1); return; }
        var sheet = sheet(R.string.chatgpt_account_choose);
        for (int i = 0; i < accounts.length; i++) {
            int index = i;
            sheet.content.addView(ui.option(null, accounts[i], null, TEXT, ui.icon("Next", MUTED), () -> {
                sheet.dismiss();
                start(index);
            }));
        }
        sheet.add("Plus", R.string.chatgpt_account_other, BLUE, () -> start(-1));
        sheet.show();
    }

    private void start(int index) {
        pending = true;
        auth.signIn(app, index, error -> {
            pending = false;
            if (app.isFinishing() || app.isDestroyed()) return;
            if (current != null) current.dismiss();
            changed.run();
            if (error != null) {
                int message = error instanceof ChatGptAuth.PlanDenied ? R.string.chatgpt_denied
                        : error instanceof ChatGptAuth.SignInRequired ? R.string.chatgpt_sign_again : R.string.chatgpt_account_failed;
                notice(R.string.chatgpt, message, false);
            } else if (auth.firstUse()) {
                notice(R.string.chatgpt_account_welcome, R.string.chatgpt_account_plan, true);
            } else app.toast(app.getString(R.string.chatgpt_plan));
        });
        changed.run();
    }

    void cancel() {
        if (current != null) current.dismiss();
        if (!pending) return;
        auth.cancelSignIn();
        pending = false;
        changed.run();
    }

    private void signOut() {
        auth.signOut(revoked -> {
            if (!revoked && !app.isFinishing() && !app.isDestroyed())
                notice(R.string.chatgpt, R.string.chatgpt_account_revoke_failed, false);
        });
        changed.run();
    }

    void usage() {
        try {
            app.startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("https://chatgpt.com/settings/usage"))
                    .addCategory(Intent.CATEGORY_BROWSABLE));
        } catch (RuntimeException unavailable) { app.toast(app.getString(R.string.chatgpt_unavailable)); }
    }

    private MobileUi.Sheet sheet(int title) {
        if (current != null) current.dismiss();
        var sheet = ui.sheet(app.getString(title));
        current = sheet;
        sheet.setOnDismissListener(ignored -> { if (current == sheet) current = null; });
        return sheet;
    }

    private void detail(MobileUi.Sheet sheet, int text) {
        sheet.content.addView(ui.text(app.getString(text), 15, MUTED, false));
        ui.space(sheet.content, 12);
    }

    private void notice(int title, int message, boolean welcome) {
        var sheet = sheet(title);
        detail(sheet, message);
        if (welcome) {
            detail(sheet, R.string.chatgpt_account_sharing);
            sheet.add("Clock", R.string.chatgpt_usage, this::usage);
        }
        sheet.content.addView(ui.link(welcome ? R.string.chatgpt_account_got_it : R.string.ok, BLUE, sheet::dismiss));
        sheet.show();
    }
}
