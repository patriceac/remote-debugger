package com.patrice.remotedebugger;

import android.content.Context;
import android.content.res.Configuration;
import android.os.LocaleList;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.util.Locale;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertThrows;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34)
public class PhoneLocalizationTest {
    @Test public void frenchFranceUsesFrenchForLabelsAndFormattedMessages() {
        var french = forLocale(Locale.FRANCE);
        assertEquals("Appareils", french.getString(R.string.devices));
        assertEquals("Recevoir de l’aide", new MobileUi(french).receiveButton(() -> {}).getContentDescription());
        assertEquals("Retirer PC-LAB\u00a0?", french.getString(R.string.remove_device_title, "PC-LAB"));
    }

    @Test public void englishAndUnsupportedLanguagesUseEnglish() {
        for (Locale locale : new Locale[]{Locale.US, Locale.GERMANY}) {
            var context = forLocale(locale);
            assertEquals("Devices", context.getString(R.string.devices));
            assertEquals("Receive support", new MobileUi(context).receiveButton(() -> {}).getContentDescription());
            assertEquals("Remove PC-LAB?", context.getString(R.string.remove_device_title, "PC-LAB"));
        }
    }

    @Test public void invalidAddressMessageUsesTheCurrentUiLanguage() {
        var error = assertThrows(IllegalArgumentException.class, () -> SupportClient.Address.parse("host:no"));
        assertEquals("Saisissez un port TCP valide.", UiError.message(forLocale(Locale.FRANCE), error, R.string.operation_failed));
        assertEquals("Enter a valid TCP port.", UiError.message(forLocale(Locale.GERMANY), error, R.string.operation_failed));
    }

    private static Context forLocale(Locale locale) {
        var app = RuntimeEnvironment.getApplication();
        var config = new Configuration(app.getResources().getConfiguration());
        config.setLocales(new LocaleList(locale));
        return app.createConfigurationContext(config);
    }
}
