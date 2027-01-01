package dev.neutrino.client;

import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import java.util.HashSet;
import java.util.Set;

/**
 * Everything that goes to the host as input, in the core's event format.
 * Keys from any keyboard go through `key`; the pointer, buttons and wheel
 * come from `InputView`.
 */
final class Input {
    /** Caps Lock's scancode. */
    static final int CAPS_LOCK = 0x3A;

    private long handle;
    /** Called when the release hotkey (Ctrl+Alt+Shift) is pressed. */
    private final Runnable onRelease;
    /** Caps Lock as the host was last told; not yet told until `locksSent`. */
    private boolean capsLock, locksSent;
    private boolean capsHeld;
    /** Told when anything but typed text may have moved the host's text cursor. */
    private Runnable onCursorMoved = () -> {};
    /** Ctrl, Alt and Win keys held on Neutrino's rows. */
    private final Set<Integer> modifiers = new HashSet<>();
    private final KeyCharacterMap keyMap = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD);

    Input(long handle, Runnable onRelease) {
        this.handle = handle;
        this.onRelease = onRelease;
    }

    void onCursorMoved(Runnable r) {
        onCursorMoved = r;
    }

    /** Whether a letter typed now is a shortcut (Ctrl+C), not text. */
    boolean shortcut() {
        return !modifiers.isEmpty();
    }

    /** The connection is going away: whatever still comes in goes nowhere. */
    void close() {
        handle = 0;
    }

    /** Raw counts; the host moves its pointer exactly that many pixels. */
    void move(int dx, int dy) {
        while (dx != 0 || dy != 0) {
            int x = Math.max(-32768, Math.min(32767, dx)), y = Math.max(-32768, Math.min(32767, dy));
            Native.sendInput(handle, new int[] {1, 0, 0, 0, x, y});
            dx -= x;
            dy -= y;
        }
    }

    /** Puts the host's pointer in the picture: 0..1 across and down it. */
    void moveTo(float x, float y) {
        int ix = Math.max(0, Math.min(65535, (int) (x * 65536))), iy = Math.max(0, Math.min(65535, (int) (y * 65536)));
        Native.sendInput(handle, new int[] {6, 0, 0, 0, ix, iy});
    }

    /** 1 left, 2 right, 3 middle, 4 back (X1), 5 forward (X2). */
    void button(int b, boolean down) {
        if (down) onCursorMoved.run();
        Native.sendInput(handle, new int[] {2, down ? 1 : 0, b, 0, 0, 0});
    }

    void click(int b) {
        onCursorMoved.run();
        Native.sendInput(handle, new int[] {2, 1, b, 0, 0, 0, 2, 0, b, 0, 0, 0});
    }

    /** In 1/120 notches: v positive scrolls up, h positive scrolls right. */
    void wheel(int v, int h) {
        if (v != 0 || h != 0) Native.sendInput(handle, new int[] {3, 0, 0, 0, h, v});
    }

    /** Keys pressed together, as a shortcut. */
    void chord(int... scancodes) {
        onCursorMoved.run();
        int n = scancodes.length;
        int[] events = new int[n * 12];
        for (int i = 0; i < n; i++) {
            events[i * 6] = events[(2 * n - 1 - i) * 6] = 4;
            events[i * 6 + 1] = 1;
            events[i * 6 + 3] = events[(2 * n - 1 - i) * 6 + 3] = scancodes[i];
        }
        Native.sendInput(handle, events);
    }

    /** While on, the wheel zooms: Ctrl is down, unless it already was. */
    void zooming(boolean on) {
        if (!modifiers.contains(0x1D)) Native.sendInput(handle, new int[] {4, on ? 1 : 0, 0, 0x1D, 0, 0});
    }

    void releaseAll() {
        modifiers.clear();
        capsHeld = false;
        Native.releaseAll(handle);
    }

    /** A key from any keyboard. False when it's not for the host (system keys stay on the phone). */
    boolean key(KeyEvent e) {
        int code = e.getKeyCode();
        int action = e.getAction();
        if (action == KeyEvent.ACTION_MULTIPLE) return false;
        // Back, Home, volume, media, brightness, power, camera...: this device's.
        if (code != KeyEvent.KEYCODE_MENU && e.isSystem()) return false;
        boolean down = action == KeyEvent.ACTION_DOWN;
        if (down && e.getDeviceId() != KeyCharacterMap.VIRTUAL_KEYBOARD) onCursorMoved.run();
        if (code == KeyEvent.KEYCODE_CAPS_LOCK) {
            if (e.getRepeatCount() == 0) scancode(CAPS_LOCK, down);
            return true;
        }
        // A hardware keyboard's Caps Lock is its own: the host's follows it.
        // Android's only changes as the key comes up, the host's as it goes down.
        if (!capsHeld && e.getDeviceId() != KeyCharacterMap.VIRTUAL_KEYBOARD && e.isCapsLockOn() != capsLock) {
            setCapsLock(e.isCapsLockOn());
        }
        syncLocks();
        if (down && e.isCtrlPressed() && e.isAltPressed() && e.isShiftPressed()) {
            onRelease.run();
            return true;
        }
        int sc = KeyMap.scancode(e);
        if (sc == 0) return false;
        // Repeats are made on the host.
        if (e.getRepeatCount() > 0) return true;
        // An on-screen keyboard's capital comes as the key with Shift in its
        // state, not as a Shift press: press Shift around it.
        boolean shifted = e.getDeviceId() == KeyCharacterMap.VIRTUAL_KEYBOARD && e.isShiftPressed()
                && code != KeyEvent.KEYCODE_SHIFT_LEFT && code != KeyEvent.KEYCODE_SHIFT_RIGHT;
        if (shifted && down) Native.sendInput(handle, new int[] {4, 1, 0, 0x2A, 0, 0});
        Native.sendInput(handle, new int[] {4, down ? 1 : 0, 0, sc, 0, 0});
        if (shifted && !down) Native.sendInput(handle, new int[] {4, 0, 0, 0x2A, 0, 0});
        return true;
    }

    /** A key going down or up. Caps Lock is pressed like any other (games use it as one), which toggles the host's. */
    void scancode(int sc, boolean down) {
        if (down) onCursorMoved.run();
        if (sc == 0x1D || sc == 0xE01D || sc == 0x38 || sc == 0xE038 || sc == 0xE05B) {
            if (down) modifiers.add(sc);
            else modifiers.remove(sc);
        }
        syncLocks();
        if (sc == CAPS_LOCK) {
            capsHeld = down;
            if (down) capsLock = !capsLock;
        }
        Native.sendInput(handle, new int[] {4, down ? 1 : 0, 0, sc, 0, 0});
    }

    boolean capsLock() {
        return capsLock;
    }

    /** Sets the host's Caps Lock, whatever it was (and Num Lock on). */
    void setCapsLock(boolean on) {
        capsLock = on;
        locksSent = false;
        syncLocks();
    }

    private void syncLocks() {
        if (locksSent) return;
        locksSent = true;
        Native.sendInput(handle, new int[] {5, capsLock ? 1 : 0, 1, 0, 0, 0});
    }

    /** Text (ASCII) from the phone's keyboard, typed as the keys that make it. */
    void type(String text) {
        KeyEvent[] events = text.isEmpty() ? null : keyMap.getEvents(text.toCharArray());
        if (events != null) for (KeyEvent e : events) key(e);
    }

    /** One press of the key with this scancode. */
    void tap(int sc) {
        Native.sendInput(handle, new int[] {4, 1, 0, sc, 0, 0, 4, 0, 0, sc, 0, 0});
    }
}
