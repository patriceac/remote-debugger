package com.patrice.remotedebugger;

import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Canvas;

import java.io.IOException;
import java.nio.ByteBuffer;

final class JpegRegions {
    private Bitmap last;
    private String layout;
    private long sequence;

    Bitmap decode(Wire.Packet packet, String layoutId) throws IOException {
        Bitmap base = last;
        last = null; // A rejected update breaks the chain until another full frame arrives.
        boolean region = packet.kind() == 4;
        byte[] data = packet.payload();
        int offset = region ? 4 : 0;
        if ((!region && packet.kind() != 1) || layoutId == null || layoutId.isEmpty() ||
                data == null || data.length > Wire.MAX_FRAME - Wire.PACKET_HEADER || data.length < offset + 4 ||
                data[offset] != -1 || data[offset + 1] != (byte) 0xd8 ||
                data[data.length - 2] != -1 || data[data.length - 1] != (byte) 0xd9)
            throw new IOException("Invalid JPEG frame.");
        int x = 0, y = 0;
        if (region) {
            if (base == null || base.isRecycled() || !layoutId.equals(layout) || packet.sequence() != sequence + 1)
                throw new IOException("Missing JPEG region base.");
            var header = ByteBuffer.wrap(data);
            x = Short.toUnsignedInt(header.getShort());
            y = Short.toUnsignedInt(header.getShort());
        }

        var size = new BitmapFactory.Options();
        size.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(data, offset, data.length - offset, size);
        int w = size.outWidth, h = size.outHeight;
        if (w < 1 || h < 1 || w > 8192 || h > 8192 || (long) w * h > 8_388_608 ||
                (region && (x + w > base.getWidth() || y + h > base.getHeight())))
            throw new IOException("Invalid JPEG dimensions.");
        Bitmap image = BitmapFactory.decodeByteArray(data, offset, data.length - offset);
        if (image == null || image.getWidth() != w || image.getHeight() != h)
            throw new IOException("Invalid JPEG data.");
        if (region) {
            // The UI can still be drawing the previous snapshot.
            try {
                Bitmap next = base.copy(Bitmap.Config.ARGB_8888, true);
                if (next == null) throw new IOException("Could not copy the screen frame.");
                new Canvas(next).drawBitmap(image, x, y, null);
                last = next;
            } finally { image.recycle(); }
        } else last = image;
        layout = layoutId;
        sequence = packet.sequence();
        return last;
    }
}
