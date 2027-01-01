package dev.neutrino.client;

import android.util.SparseIntArray;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;

/**
 * Keys → Windows set-1 scancodes (0xE0xx = extended).
 *
 * A hardware keyboard is mapped by its physical key (the Linux scancode
 * Android reports), so Windows applies its own layout to it, exactly like a
 * keyboard plugged into the host. Keys from the on-screen keyboard have no
 * physical key: they're mapped by key code, as on a US keyboard.
 */
final class KeyMap {
    private KeyMap() {}

    /** Linux input scancodes 1..88 equal set-1; these are the rest. */
    private static final SparseIntArray LINUX = new SparseIntArray();
    private static final SparseIntArray CODES = new SparseIntArray();

    static {
        int[][] linux = {
                {96, 0xE01C}, {97, 0xE01D}, {98, 0xE035}, {99, 0xE037}, {100, 0xE038}, {102, 0xE047},
                {103, 0xE048}, {104, 0xE049}, {105, 0xE04B}, {106, 0xE04D}, {107, 0xE04F}, {108, 0xE050},
                {109, 0xE051}, {110, 0xE052}, {111, 0xE053}, {117, 0x59}, {125, 0xE05B}, {126, 0xE05C},
                {127, 0xE05D},
        };
        for (int[] e : linux) LINUX.put(e[0], e[1]);

        int[] letters = {0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32,
                0x31, 0x18, 0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C};
        for (int i = 0; i < 26; i++) CODES.put(KeyEvent.KEYCODE_A + i, letters[i]);
        for (int i = 1; i <= 9; i++) CODES.put(KeyEvent.KEYCODE_0 + i, 0x01 + i);
        CODES.put(KeyEvent.KEYCODE_0, 0x0B);
        for (int i = 0; i < 10; i++) CODES.put(KeyEvent.KEYCODE_F1 + i, 0x3B + i);
        int[] numpad = {0x52, 0x4F, 0x50, 0x51, 0x4B, 0x4C, 0x4D, 0x47, 0x48, 0x49};
        for (int i = 0; i < 10; i++) CODES.put(KeyEvent.KEYCODE_NUMPAD_0 + i, numpad[i]);
        int[][] codes = {
                {KeyEvent.KEYCODE_F11, 0x57}, {KeyEvent.KEYCODE_F12, 0x58},
                {KeyEvent.KEYCODE_ENTER, 0x1C}, {KeyEvent.KEYCODE_ESCAPE, 0x01}, {KeyEvent.KEYCODE_DEL, 0x0E},
                {KeyEvent.KEYCODE_FORWARD_DEL, 0xE053}, {KeyEvent.KEYCODE_TAB, 0x0F}, {KeyEvent.KEYCODE_SPACE, 0x39},
                {KeyEvent.KEYCODE_MINUS, 0x0C}, {KeyEvent.KEYCODE_EQUALS, 0x0D},
                {KeyEvent.KEYCODE_LEFT_BRACKET, 0x1A}, {KeyEvent.KEYCODE_RIGHT_BRACKET, 0x1B},
                {KeyEvent.KEYCODE_BACKSLASH, 0x2B}, {KeyEvent.KEYCODE_SEMICOLON, 0x27},
                {KeyEvent.KEYCODE_APOSTROPHE, 0x28}, {KeyEvent.KEYCODE_GRAVE, 0x29},
                {KeyEvent.KEYCODE_COMMA, 0x33}, {KeyEvent.KEYCODE_PERIOD, 0x34}, {KeyEvent.KEYCODE_SLASH, 0x35},
                {KeyEvent.KEYCODE_SHIFT_LEFT, 0x2A}, {KeyEvent.KEYCODE_SHIFT_RIGHT, 0x36},
                {KeyEvent.KEYCODE_CTRL_LEFT, 0x1D}, {KeyEvent.KEYCODE_CTRL_RIGHT, 0xE01D},
                {KeyEvent.KEYCODE_ALT_LEFT, 0x38}, {KeyEvent.KEYCODE_ALT_RIGHT, 0xE038},
                {KeyEvent.KEYCODE_META_LEFT, 0xE05B}, {KeyEvent.KEYCODE_META_RIGHT, 0xE05C},
                {KeyEvent.KEYCODE_MENU, 0xE05D},
                {KeyEvent.KEYCODE_DPAD_UP, 0xE048}, {KeyEvent.KEYCODE_DPAD_DOWN, 0xE050},
                {KeyEvent.KEYCODE_DPAD_LEFT, 0xE04B}, {KeyEvent.KEYCODE_DPAD_RIGHT, 0xE04D},
                {KeyEvent.KEYCODE_MOVE_HOME, 0xE047}, {KeyEvent.KEYCODE_MOVE_END, 0xE04F},
                {KeyEvent.KEYCODE_PAGE_UP, 0xE049}, {KeyEvent.KEYCODE_PAGE_DOWN, 0xE051},
                {KeyEvent.KEYCODE_INSERT, 0xE052}, {KeyEvent.KEYCODE_SYSRQ, 0xE037},
                {KeyEvent.KEYCODE_SCROLL_LOCK, 0x46}, {KeyEvent.KEYCODE_NUM_LOCK, 0x45},
                {KeyEvent.KEYCODE_NUMPAD_DIVIDE, 0xE035}, {KeyEvent.KEYCODE_NUMPAD_MULTIPLY, 0x37},
                {KeyEvent.KEYCODE_NUMPAD_SUBTRACT, 0x4A}, {KeyEvent.KEYCODE_NUMPAD_ADD, 0x4E},
                {KeyEvent.KEYCODE_NUMPAD_DOT, 0x53}, {KeyEvent.KEYCODE_NUMPAD_ENTER, 0xE01C},
                {KeyEvent.KEYCODE_NUMPAD_EQUALS, 0x59},
        };
        for (int[] e : codes) CODES.put(e[0], e[1]);
    }

    /** The scancode for `e`, or 0 if Windows has no such key. */
    static int scancode(KeyEvent e) {
        if (e.getDeviceId() != KeyCharacterMap.VIRTUAL_KEYBOARD && e.getScanCode() > 0) {
            int sc = e.getScanCode();
            // Caps Lock is synced as a state, never sent as a key.
            if (sc == 58) return 0;
            if (sc <= 88) return sc;
            return LINUX.get(sc, 0);
        }
        return CODES.get(e.getKeyCode(), 0);
    }
}
