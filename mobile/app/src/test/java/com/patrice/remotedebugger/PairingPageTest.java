package com.patrice.remotedebugger;

import com.google.zxing.BinaryBitmap;
import com.google.zxing.RGBLuminanceSource;
import com.google.zxing.common.HybridBinarizer;
import com.google.zxing.qrcode.QRCodeReader;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertThrows;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34)
public class PairingPageTest {
    @Test public void displayedCodesRoundTripAndOnlyAnInvitationCanPair() throws Exception {
        String token = "ABCDEF01".repeat(8);
        assertEquals(token, PhonePairing.qrToken(read("RDPAIR1:" + token)));
        String url = "https://example.com/install#" + token;
        String link = read(url);
        assertEquals(url, link);
        assertThrows(PhonePairing.Failure.class, () -> PhonePairing.qrToken(link));
    }

    private String read(String value) throws Exception {
        int size = 244;
        var image = PairingPage.qrBitmap(value, size);
        int[] pixels = new int[size * size];
        image.getPixels(pixels, 0, size, 0, 0, size, size);
        var source = new RGBLuminanceSource(size, size, pixels);
        return new QRCodeReader().decode(new BinaryBitmap(new HybridBinarizer(source))).getText();
    }
}
