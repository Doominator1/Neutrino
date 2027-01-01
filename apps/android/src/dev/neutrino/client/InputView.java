package dev.neutrino.client;

import android.content.Context;
import android.text.InputType;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;

/**
 * The stream's input surface, over the whole screen.
 *
 * - A mouse (Bluetooth or USB) is captured on its first click: raw,
 *   unaccelerated counts go to the host, which moves its pointer 1:1, like
 *   the Mac's captured mouse. Ctrl+Alt+Shift, or leaving the app, releases it.
 * - Fingers work as a trackpad or a touchscreen (`Fingers`).
 * - It's also what the phone's keyboard types into (see `TextInput`).
 */
final class InputView extends View {
    interface Listener {
        void onCapture(boolean captured);

        /** A finger touched the screen. */
        void onFinger();

        /** A key from a hardware keyboard; whether it's been taken. */
        boolean onHardwareKey(KeyEvent e);
    }

    private final Input input;
    private final Listener listener;
    final Fingers fingers;

    // Captured mouse.
    private int buttons;
    private float mouseWheelV, mouseWheelH;

    private TextInput text;

    InputView(Context c, Input input, Listener listener) {
        super(c);
        this.input = input;
        this.listener = listener;
        fingers = new Fingers(this, input);
        setFocusable(true);
        setFocusableInTouchMode(true);
        input.onCursorMoved(() -> {
            if (text != null) text.reset();
        });
    }

    // ---- fingers and the uncaptured mouse

    @Override
    public boolean onTouchEvent(MotionEvent e) {
        if (e.isFromSource(InputDevice.SOURCE_MOUSE)) {
            if (e.getActionMasked() == MotionEvent.ACTION_DOWN) requestPointerCapture();
            return true;
        }
        if (e.getActionMasked() == MotionEvent.ACTION_DOWN) listener.onFinger();
        fingers.onTouch(e);
        return true;
    }

    @Override
    public boolean onGenericMotionEvent(MotionEvent e) {
        // An uncaptured mouse hovering or scrolling: nothing until it clicks.
        return e.isFromSource(InputDevice.SOURCE_MOUSE) || super.onGenericMotionEvent(e);
    }

    // ---- the captured mouse

    @Override
    public boolean onCapturedPointerEvent(MotionEvent e) {
        if (e.getActionMasked() == MotionEvent.ACTION_SCROLL) {
            mouseWheelV += e.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120;
            mouseWheelH += e.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120;
            int v = (int) mouseWheelV, h = (int) mouseWheelH;
            mouseWheelV -= v;
            mouseWheelH -= h;
            input.wheel(v, h);
        } else {
            float dx = e.getX(), dy = e.getY();
            for (int i = 0; i < e.getHistorySize(); i++) {
                dx += e.getHistoricalX(i);
                dy += e.getHistoricalY(i);
            }
            int ix = Math.round(dx), iy = Math.round(dy);
            if (ix != 0 || iy != 0) input.move(ix, iy);
        }
        int b = e.getButtonState();
        int[][] map = {
                {MotionEvent.BUTTON_PRIMARY, 1}, {MotionEvent.BUTTON_SECONDARY, 2}, {MotionEvent.BUTTON_TERTIARY, 3},
                {MotionEvent.BUTTON_BACK, 4}, {MotionEvent.BUTTON_FORWARD, 5},
        };
        for (int[] m : map) {
            if (((b ^ buttons) & m[0]) != 0) input.button(m[1], (b & m[0]) != 0);
        }
        buttons = b;
        return true;
    }

    @Override
    public void onPointerCaptureChange(boolean captured) {
        if (!captured) {
            buttons = 0;
            input.releaseAll();
        }
        listener.onCapture(captured);
    }

    // ---- hardware keyboards

    static boolean fromKeyboard(KeyEvent e) {
        InputDevice d = e.getDevice();
        return d != null && !d.isVirtual() && d.getKeyboardType() == InputDevice.KEYBOARD_TYPE_ALPHABETIC;
    }

    /** Taken before the phone's keyboard app sees them: it keeps some for itself. */
    @Override
    public boolean dispatchKeyEventPreIme(KeyEvent e) {
        return fromKeyboard(e) && listener.onHardwareKey(e) || super.dispatchKeyEventPreIme(e);
    }

    // ---- the on-screen keyboard

    @Override
    public boolean onCheckIsTextEditor() {
        return true;
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo a) {
        a.inputType = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_AUTO_CORRECT
                | InputType.TYPE_TEXT_FLAG_MULTI_LINE;
        a.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_FLAG_NO_EXTRACT_UI;
        a.initialSelStart = a.initialSelEnd = 0;
        text = new TextInput(this, input);
        return text;
    }
}
