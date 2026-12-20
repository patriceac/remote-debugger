package com.patrice.remotedebugger;

import android.graphics.Bitmap;
import android.graphics.Color;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.GraphicsMode;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, manifest = Config.NONE)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
public class JpegRegionsTest {
    private static byte[] jpeg(int width, int color) {
        Bitmap image = Bitmap.createBitmap(width, 16, Bitmap.Config.ARGB_8888);
        image.eraseColor(color);
        var bytes = new ByteArrayOutputStream();
        assertTrue(image.compress(Bitmap.CompressFormat.JPEG, 95, bytes));
        image.recycle();
        return bytes.toByteArray();
    }

    @Test public void regionsPreservePublishedPixelsAndRequireAnUnbrokenMatchingBase() throws Exception {
        var decoder = new JpegRegions();
        var full = new Wire.Packet(1, 0, jpeg(288, Color.BLACK));
        byte[] white = jpeg(16, Color.WHITE);
        byte[] data = ByteBuffer.allocate(4 + white.length).putShort((short) 272).putShort((short) 0).put(white).array();
        var patch = new Wire.Packet(4, 1, data);
        assertThrows(IOException.class, () -> decoder.decode(patch, "a"));
        Bitmap previous = decoder.decode(full, "a");
        Bitmap next = decoder.decode(patch, "a");
        assertTrue(Color.red(previous.getPixel(272, 0)) < 16);
        assertTrue(Color.red(next.getPixel(271, 0)) < 16);
        assertTrue(Color.red(next.getPixel(272, 0)) > 240);
        var follow = new Wire.Packet(4, 2, data);
        assertThrows(IOException.class, () -> decoder.decode(follow, "b"));
        assertThrows(IOException.class, () -> decoder.decode(follow, "a"));
        decoder.decode(full, "a");
        assertThrows(IOException.class, () -> decoder.decode(follow, "a"));
        decoder.decode(full, "a");
        ByteBuffer.wrap(data).putShort((short) 273);
        assertThrows(IOException.class, () -> decoder.decode(patch, "a"));
    }
}
