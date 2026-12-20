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
        assertEquals("Recevoir de l’aide", new MobileUi(french).receiveButton(PhoneReceiveService.state(), () -> {}).getContentDescription());
        assertEquals("Retirer PC-LAB\u00a0?", french.getString(R.string.remove_device_title, "PC-LAB"));
    }

    @Test public void englishAndUnsupportedLanguagesUseEnglish() {
        for (Locale locale : new Locale[]{Locale.US, Locale.GERMANY}) {
            var context = forLocale(locale);
            assertEquals("Devices", context.getString(R.string.devices));
            assertEquals("Receive support", new MobileUi(context).receiveButton(PhoneReceiveService.state(), () -> {}).getContentDescription());
            assertEquals("Remove PC-LAB?", context.getString(R.string.remove_device_title, "PC-LAB"));
        }
    }

    @Test public void deviceListNamesOnlyTheActiveController() {
        var ui = new MobileUi(forLocale(Locale.US));
        var active = new PhoneReceiveService.State(true, true, false, true, "", "PC-PATRICE", "", 100);
        assertEquals("Sharing with PC-PATRICE", ui.receiveButton(active, () -> {}).getContentDescription());
    }

    @Test public void routeOnlyAppearsWhileConnectedAndConfirmsTheWanSwitch() {
        var english = forLocale(Locale.US);
        var french = forLocale(Locale.FRANCE);
        int connected = R.string.connected;
        assertEquals("Connected · Relay", english.getString(MainActivity.routeLabel(connected, ConnectionRoute.RELAY, ConnectionRoute.WAN, false)));
        assertEquals("Relay → WAN", english.getString(MainActivity.routeLabel(connected, ConnectionRoute.WAN, null, true)));
        assertEquals("Connected · WAN", english.getString(MainActivity.routeLabel(connected, null, ConnectionRoute.WAN, false)));
        assertEquals("Connecté · LAN", french.getString(MainActivity.routeLabel(connected, null, ConnectionRoute.LAN, false)));
        assertEquals("Relais → WAN", french.getString(MainActivity.routeLabel(connected, ConnectionRoute.WAN, null, true)));
        assertEquals(R.string.reconnecting, MainActivity.routeLabel(R.string.reconnecting, ConnectionRoute.WAN, null, true));
        assertEquals(R.string.connecting, MainActivity.routeLabel(connected, null, null, false));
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
