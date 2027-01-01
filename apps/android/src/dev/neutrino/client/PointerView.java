package dev.neutrino.client;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.RectF;
import android.view.View;
import java.nio.ByteBuffer;

/** The host's pointer when it's drawn here: exactly over the picture, in stream pixels. */
final class PointerView extends View {
    private final Paint paint = new Paint(Paint.FILTER_BITMAP_FLAG);
    private final RectF place = new RectF();
    private Bitmap shape;
    private int hotX, hotY, x, y, streamW = 1;
    private boolean shown;

    PointerView(Context c) {
        super(c);
    }

    void setStreamWidth(int w) {
        streamW = Math.max(1, w);
        invalidate();
    }

    void setShape(byte[] rgba, int w, int h, int hotX, int hotY) {
        shape = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
        shape.copyPixelsFromBuffer(ByteBuffer.wrap(rgba));
        this.hotX = hotX;
        this.hotY = hotY;
        invalidate();
    }

    void move(int x, int y, boolean visible) {
        this.x = x;
        this.y = y;
        shown = visible;
        invalidate();
    }

    @Override
    protected void onDraw(Canvas c) {
        if (!shown || shape == null) return;
        float s = (float) getWidth() / streamW;
        place.set(0, 0, shape.getWidth() * s, shape.getHeight() * s);
        place.offset((x - hotX) * s, (y - hotY) * s);
        c.drawBitmap(shape, null, place, paint);
    }
}
