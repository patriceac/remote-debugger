package com.patrice.remotedebugger;

import android.content.Context;

import java.io.IOException;

interface UiError {
    String text(Context context);

    static String message(Context context, Exception error, int fallback) {
        if (error instanceof UiError local) return local.text(context);
        String detail = error.getMessage();
        return detail == null || detail.isBlank() ? context.getString(fallback) : detail;
    }

    final class Io extends IOException implements UiError {
        private final int stringId;
        private final Object[] arguments;

        Io(int stringId, Object... arguments) { this(stringId, null, arguments); }

        Io(int stringId, Throwable cause, Object... arguments) {
            super(cause);
            this.stringId = stringId;
            this.arguments = arguments;
        }

        @Override public String text(Context context) { return context.getString(stringId, arguments); }
    }

    final class Input extends IllegalArgumentException implements UiError {
        private final int stringId;

        Input(int stringId) { this.stringId = stringId; }

        @Override public String text(Context context) { return context.getString(stringId); }
    }
}
