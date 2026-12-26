package com.patrice.remotedebugger;

import android.app.Notification;
import android.app.NotificationManager;
import android.content.pm.ServiceInfo;
import android.content.Intent;
import android.os.Looper;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import java.util.concurrent.CompletableFuture;
import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34)
public class PhoneReceiveServiceTest {
    @Test public void onlyDeviceShutdownStopsTheReceiver() {
        var service = Robolectric.setupService(PhoneReceiveService.class);
        try {
            service.startWaiting();
            service.sendBroadcast(new Intent(Intent.ACTION_SCREEN_OFF));
            service.sendBroadcast(new Intent(Intent.ACTION_SHUTDOWN));
            service.sendBroadcast(new Intent(Intent.ACTION_SHUTDOWN).addFlags(Intent.FLAG_RECEIVER_FOREGROUND)
                    .putExtra(Intent.EXTRA_SHUTDOWN_USERSPACE_ONLY, true));
            shadowOf(Looper.getMainLooper()).idle();
            assertTrue(PhoneReceiveService.state().listening());
            service.sendBroadcast(new Intent(Intent.ACTION_SHUTDOWN).addFlags(Intent.FLAG_RECEIVER_FOREGROUND));
            shadowOf(Looper.getMainLooper()).idle();
            assertFalse(PhoneReceiveService.state().listening());
        } finally { service.onDestroy(); }
    }

    @Test public void backgroundRequestAlertsWithoutSharingUntilAndroidApproves() {
        var service = Robolectric.setupService(PhoneReceiveService.class);
        var notices = shadowOf(service.getSystemService(NotificationManager.class));
        Runnable activity = () -> {};
        var approval = new CompletableFuture<Boolean>();
        try {
            PhoneReceiveService.listen(activity);
            service.startWaiting();
            PhoneReceiveService.unlisten(activity);
            assertTrue(PhoneReceiveService.state().listening());
            assertEquals(ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE, service.getForegroundServiceType());
            var waiting = shadowOf(service).getLastForegroundNotification();
            assertEquals(service.getString(R.string.receive_stop_waiting), waiting.actions[0].title);
            service.requestCapture("Studio PC", approval);
            var request = notices.getNotification(403);
            assertTrue(request.extras.getString(Notification.EXTRA_TEXT).contains("Studio PC"));
            assertEquals(PhoneReceiveService.VIEW_SESSION, shadowOf(request.contentIntent).getSavedIntent().getAction());
            PhoneReceiveService.listen(activity);
            assertNull(notices.getNotification(403));
            assertTrue(PhoneReceiveService.state().pendingCapture());
            assertFalse(PhoneReceiveService.state().sharing());
            assertFalse(approval.isDone());
        } finally {
            PhoneReceiveService.unlisten(activity);
            service.onDestroy();
        }
        assertFalse(approval.join());
        assertFalse(PhoneReceiveService.state().listening());
    }
}
