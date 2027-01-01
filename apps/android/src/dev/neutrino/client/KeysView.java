package dev.neutrino.client;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Rect;
import android.graphics.Typeface;
import android.util.SparseArray;
import android.util.SparseIntArray;
import android.view.HapticFeedbackConstants;
import android.view.MotionEvent;
import android.view.View;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;

/**
 * Neutrino's own keys, below the picture: the PC rows (Esc, F keys,
 * modifiers, navigation, arrows), and under them, as a full keyboard, the
 * typing block. With the phone's keyboard open only the PC rows show, right
 * above it: the same rows, from the same code.
 *
 * They're real keys: each goes down when a finger lands on it and up when
 * that finger lifts, any number at a time, and the host repeats a held one.
 * A finger keeps the key it landed on wherever it slides.
 */
final class KeysView extends View {
    /** Not a scancode: the switch between keyboards. */
    private static final int SWITCH = -1;

    private static final class Key {
        final String label, shifted;
        final int code;
        final float units;
        /** Its whole share of the panel; neighbours touch, so no tap falls between keys. */
        final Rect cell = new Rect();

        Key(String label, String shifted, int code, float units) {
            this.label = label;
            this.shifted = shifted;
            this.code = code;
            this.units = units;
        }
    }

    private static Key k(String label, int code) { return new Key(label, null, code, 1); }
    private static Key k(String label, int code, double units) { return new Key(label, null, code, (float) units); }
    private static Key k(String label, String shifted, int code) { return new Key(label, shifted, code, 1); }

    /** The PC keys, across a wide panel and across a narrow one (a phone held upright). */
    private static final Key[][] PC_WIDE = {
            {k("Esc", 0x01), k("F1", 0x3B), k("F2", 0x3C), k("F3", 0x3D), k("F4", 0x3E), k("F5", 0x3F), k("F6", 0x40),
                    k("F7", 0x41), k("F8", 0x42), k("F9", 0x43), k("F10", 0x44), k("F11", 0x57), k("F12", 0x58),
                    k("PrtSc", 0xE037), k("Ins", 0xE052), k("Del", 0xE053), k("⇄", SWITCH)},
            {k("Tab", 0x0F), k("Ctrl", 0x1D), k("Shift", 0x2A), k("Win", 0xE05B), k("Alt", 0x38), k("Menu", 0xE05D),
                    k("ScrLk", 0x46), k("Home", 0xE047), k("End", 0xE04F), k("PgUp", 0xE049), k("PgDn", 0xE051),
                    k("←", 0xE04B), k("↑", 0xE048), k("↓", 0xE050), k("→", 0xE04D)},
    };
    private static final Key[][] PC_NARROW = {
            {k("Esc", 0x01), k("F1", 0x3B), k("F2", 0x3C), k("F3", 0x3D), k("F4", 0x3E), k("F5", 0x3F), k("F6", 0x40),
                    k("⇄", SWITCH)},
            {k("F7", 0x41), k("F8", 0x42), k("F9", 0x43), k("F10", 0x44), k("F11", 0x57), k("F12", 0x58),
                    k("PrtSc", 0xE037), k("ScrLk", 0x46)},
            {k("Ins", 0xE052), k("Del", 0xE053), k("Home", 0xE047), k("End", 0xE04F), k("PgUp", 0xE049),
                    k("PgDn", 0xE051), k("Menu", 0xE05D), k("↑", 0xE048)},
            {k("Tab", 0x0F), k("Ctrl", 0x1D), k("Shift", 0x2A), k("Win", 0xE05B), k("Alt", 0x38), k("←", 0xE04B),
                    k("↓", 0xE050), k("→", 0xE04D)},
    };
    private static final int NARROW_DP = 600;

    /** A US keyboard's typing block: widths in key units, 15 to a row. */
    private static final Key[][] TYPING = {
            {k("`", "~", 0x29), k("1", "!", 0x02), k("2", "@", 0x03), k("3", "#", 0x04), k("4", "$", 0x05),
                    k("5", "%", 0x06), k("6", "^", 0x07), k("7", "&", 0x08), k("8", "*", 0x09), k("9", "(", 0x0A),
                    k("0", ")", 0x0B), k("-", "_", 0x0C), k("=", "+", 0x0D), k("Backspace", 0x0E, 2)},
            {k("Tab", 0x0F, 1.5), k("Q", 0x10), k("W", 0x11), k("E", 0x12), k("R", 0x13), k("T", 0x14), k("Y", 0x15),
                    k("U", 0x16), k("I", 0x17), k("O", 0x18), k("P", 0x19), k("[", "{", 0x1A), k("]", "}", 0x1B),
                    new Key("\\", "|", 0x2B, 1.5f)},
            {k("Caps", Input.CAPS_LOCK, 1.75), k("A", 0x1E), k("S", 0x1F), k("D", 0x20), k("F", 0x21), k("G", 0x22), k("H", 0x23),
                    k("J", 0x24), k("K", 0x25), k("L", 0x26), k(";", ":", 0x27), k("'", "\"", 0x28),
                    k("Enter", 0x1C, 2.25)},
            {k("Shift", 0x2A, 2.25), k("Z", 0x2C), k("X", 0x2D), k("C", 0x2E), k("V", 0x2F), k("B", 0x30), k("N", 0x31),
                    k("M", 0x32), k(",", "<", 0x33), k(".", ">", 0x34), k("/", "?", 0x35), k("Shift", 0x36, 2.75)},
            {k("Ctrl", 0x1D, 1.5), k("Win", 0xE05B, 1.25), k("Alt", 0x38, 1.25), k("Space", 0x39, 7),
                    k("AltGr", 0xE038, 1.25), k("Menu", 0xE05D, 1.25), k("Ctrl", 0xE01D, 1.5)},
    };

    private final Input input;
    private final Runnable onSwitch;
    private final float density;
    private final int accent, onAccent, keyColor, inkColor, dimColor;
    private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG), ink = new Paint(Paint.ANTI_ALIAS_FLAG);
    private boolean full, narrow;
    /** The rows showing now; each fills the panel's width. */
    private Key[][] keys = {};

    /** The key each finger landed on, and how many fingers hold each scancode (Shift is on the panel twice). */
    private final SparseArray<Key> fingers = new SparseArray<>();
    private final SparseIntArray held = new SparseIntArray();

    KeysView(Context c, Input input, Runnable onSwitch) {
        super(c);
        this.input = input;
        this.onSwitch = onSwitch;
        density = c.getResources().getDisplayMetrics().density;
        accent = c.getColor(R.color.primary);
        onAccent = c.getColor(R.color.on_primary);
        keyColor = c.getColor(R.color.surface_container_highest);
        inkColor = c.getColor(R.color.on_surface);
        dimColor = c.getColor(R.color.on_surface_variant);
        ink.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        ink.setTextAlign(Paint.Align.CENTER);
        setBackgroundColor(c.getColor(R.color.surface));
        setVisibility(GONE);
    }

    /** The PC rows alone, or the full keyboard. */
    void show(boolean full) {
        if (getVisibility() == VISIBLE && this.full == full) return;
        releaseAll();
        this.full = full;
        choose();
        setVisibility(VISIBLE);
        requestLayout();
        invalidate();
    }

    void hide() {
        releaseAll();
        setVisibility(GONE);
    }

    private void choose() {
        Key[][] pc = narrow ? PC_NARROW : PC_WIDE;
        keys = Arrays.copyOf(pc, pc.length + (full ? TYPING.length : 0));
        if (full) System.arraycopy(TYPING, 0, keys, pc.length, TYPING.length);
    }

    // ---- layout

    /**
     * Rows as tall as fits a thumb, but the full keyboard aims for half the
     * height there is and the PC rows for under a third, so the picture
     * always keeps a good part of it.
     */
    @Override
    protected void onMeasure(int widthSpec, int heightSpec) {
        boolean narrow = MeasureSpec.getSize(widthSpec) < NARROW_DP * density;
        if (narrow != this.narrow) {
            releaseAll();
            this.narrow = narrow;
            choose();
        }
        int room = MeasureSpec.getSize(heightSpec) - getPaddingBottom();
        float row = Math.max(26 * density, Math.min(44 * density, room * (full ? 0.5f : 0.3f) / keys.length));
        row = Math.min(row, room * 0.6f / keys.length);
        setMeasuredDimension(MeasureSpec.getSize(widthSpec), Math.round(row) * keys.length + getPaddingBottom());
    }

    /** Whole-pixel cells: each edge is rounded once and shared by its two neighbours, so rows line up exactly. */
    @Override
    protected void onLayout(boolean changed, int l, int t, int r, int b) {
        int left = getPaddingLeft(), width = r - l - left - getPaddingRight();
        int height = (b - t - getPaddingBottom()) / keys.length;
        for (int i = 0; i < keys.length; i++) {
            float total = 0, at = 0;
            for (Key k : keys[i]) total += k.units;
            for (Key k : keys[i]) {
                int from = left + Math.round(width * at / total);
                at += k.units;
                k.cell.set(from, i * height, left + Math.round(width * at / total), (i + 1) * height);
            }
        }
        // Keys at the edges aren't the start of a Back swipe.
        setSystemGestureExclusionRects(Collections.singletonList(new Rect(0, 0, r - l, b - t)));
    }

    // ---- drawing

    @Override
    protected void onDraw(Canvas canvas) {
        int gap = Math.max(1, Math.round(1.5f * density));
        float radius = 5 * density, side = 3 * density;
        for (int i = 0; i < keys.length; i++) {
            for (Key k : keys[i]) {
                Rect c = k.cell;
                boolean lit = k.code == Input.CAPS_LOCK ? input.capsLock() : held.get(k.code) > 0;
                fill.setColor(lit ? accent : keyColor);
                canvas.drawRoundRect(c.left + gap, c.top + gap, c.right - gap, c.bottom - gap, radius, radius, fill);

                ink.setColor(lit ? onAccent : inkColor);
                ink.setTextSize(Math.min(c.height() * 0.44f, 15 * density));
                float wide = ink.measureText(k.label), fits = c.width() - 2 * gap - 2 * side;
                if (wide > fits) ink.setTextSize(ink.getTextSize() * fits / wide);
                canvas.drawText(k.label, c.exactCenterX(), c.exactCenterY() - (ink.ascent() + ink.descent()) / 2, ink);

                if (k.shifted != null) {
                    ink.setColor(lit ? onAccent : dimColor);
                    ink.setTextSize(Math.min(c.height() * 0.32f, 11 * density));
                    canvas.drawText(k.shifted, c.right - gap - side - ink.measureText("W") / 2,
                            c.top + gap - ink.ascent(), ink);
                }
            }
        }
    }

    // ---- fingers

    @Override
    public boolean onTouchEvent(MotionEvent e) {
        int i = e.getActionIndex();
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
            case MotionEvent.ACTION_POINTER_DOWN:
                press(e.getPointerId(i), keyAt((int) e.getX(i), (int) e.getY(i)));
                break;
            case MotionEvent.ACTION_POINTER_UP:
            case MotionEvent.ACTION_UP:
                release(e.getPointerId(i));
                break;
            case MotionEvent.ACTION_CANCEL:
                releaseAll();
                break;
        }
        return true;
    }

    private Key keyAt(int x, int y) {
        for (int i = 0; i < keys.length; i++) {
            for (Key k : keys[i]) if (k.cell.contains(x, y)) return k;
        }
        return null;
    }

    private void press(int finger, Key k) {
        if (k == null) return;
        performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
        fingers.put(finger, k);
        int n = held.get(k.code);
        held.put(k.code, n + 1);
        if (n == 0 && k.code != SWITCH) input.scancode(k.code, true);
        invalidate();
    }

    private void release(int finger) {
        Key k = fingers.get(finger);
        if (k == null) return;
        fingers.remove(finger);
        int n = held.get(k.code) - 1;
        held.put(k.code, n);
        invalidate();
        if (n > 0) return;
        if (k.code == SWITCH) onSwitch.run();
        else input.scancode(k.code, false);
    }

    /** Every key up, whatever fingers are still down: they press nothing until they land again. */
    void releaseAll() {
        List<Integer> down = new ArrayList<>();
        for (int i = 0; i < held.size(); i++) if (held.valueAt(i) > 0 && held.keyAt(i) >= 0) down.add(held.keyAt(i));
        fingers.clear();
        held.clear();
        for (int code : down) input.scancode(code, false);
        invalidate();
    }
}
