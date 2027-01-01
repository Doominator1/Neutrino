package dev.neutrino.client;

import android.content.Context;
import android.hardware.input.InputManager;
import android.os.Build;
import android.os.CombinedVibration;
import android.os.VibrationEffect;
import android.os.VibratorManager;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;

/** Sends every connected gamepad's state, as an Xbox 360 controller has it, and rumbles it as the host says. */
final class Gamepads implements InputManager.InputDeviceListener {
    private static final int UP = 0x1, DOWN = 0x2, LEFT = 0x4, RIGHT = 0x8;

    /** A gamepad and what the host last heard of it. */
    private static final class Pad {
        final int id;
        /** D-pads come as keys or as an axis, and triggers as either too. */
        int buttons, hat, leftKey, rightKey;
        final int[] axes = new int[6];
        int[] sent;

        Pad(int id) { this.id = id; }

        int[] state() {
            return new int[] {buttons | hat, Math.max(leftKey, axes[0]), Math.max(rightKey, axes[1]),
                    axes[2], axes[3], axes[4], axes[5]};
        }
    }

    private final long handle;
    private final InputManager devices;
    private final Pad[] pads = new Pad[4];

    Gamepads(Context c, long handle) {
        this.handle = handle;
        devices = c.getSystemService(InputManager.class);
        devices.registerInputDeviceListener(this, null);
        for (int id : devices.getInputDeviceIds()) onInputDeviceAdded(id);
    }

    /** The host unplugs its own when the session ends. */
    void stop() {
        for (int i = 0; i < pads.length; i++) rumble(i, 0, 0);
        devices.unregisterInputDeviceListener(this);
    }

    /** Lets go of everything held (the app is no longer in front). */
    void release() {
        for (Pad p : pads) {
            if (p == null) continue;
            p.buttons = p.hat = p.leftKey = p.rightKey = 0;
            java.util.Arrays.fill(p.axes, 0);
            send(p);
        }
    }

    /** Until the next call, though no longer than a minute. Android reaches a gamepad's own motors from version 12. */
    void rumble(int index, int strong, int weak) {
        InputDevice d = pads[index] == null ? null : devices.getInputDevice(pads[index].id);
        if (d == null || Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return;
        VibratorManager motors = d.getVibratorManager();
        int[] ids = motors.getVibratorIds();
        // Two are the weak one, then the strong one.
        int[] levels = ids.length == 2 ? new int[] {weak, strong} : new int[] {Math.max(strong, weak)};
        CombinedVibration.ParallelCombination all = CombinedVibration.startParallel();
        boolean any = false;
        for (int i = 0; i < Math.min(ids.length, levels.length); i++) {
            if (levels[i] == 0) continue;
            all.addVibrator(ids[i], VibrationEffect.createOneShot(60_000, levels[i]));
            any = true;
        }
        if (any) motors.vibrate(all.combine());
        else motors.cancel();
    }

    @Override
    public void onInputDeviceAdded(int id) {
        InputDevice d = devices.getInputDevice(id);
        if (d == null || d.isVirtual() || !d.supportsSource(InputDevice.SOURCE_GAMEPAD)
                || !d.supportsSource(InputDevice.SOURCE_JOYSTICK) || find(id) != null) return;
        for (int i = 0; i < pads.length; i++) {
            if (pads[i] == null) {
                pads[i] = new Pad(id);
                send(pads[i]);
                return;
            }
        }
    }

    @Override
    public void onInputDeviceRemoved(int id) {
        for (int i = 0; i < pads.length; i++) {
            if (pads[i] != null && pads[i].id == id) {
                pads[i] = null;
                Native.sendPad(handle, i, null);
            }
        }
    }

    @Override public void onInputDeviceChanged(int id) {}

    private Pad find(int id) {
        for (Pad p : pads) if (p != null && p.id == id) return p;
        return null;
    }

    private void send(Pad p) {
        int[] now = p.state();
        if (java.util.Arrays.equals(now, p.sent)) return;
        p.sent = now;
        for (int i = 0; i < pads.length; i++) if (pads[i] == p) Native.sendPad(handle, i, now);
    }

    /** A gamepad's button; false when the key isn't one. */
    boolean key(KeyEvent e) {
        Pad p = find(e.getDeviceId());
        if (p == null) return false;
        boolean down = e.getAction() == KeyEvent.ACTION_DOWN;
        int code = e.getKeyCode();
        if (code == KeyEvent.KEYCODE_BUTTON_L2) {
            p.leftKey = down ? 255 : 0;
        } else if (code == KeyEvent.KEYCODE_BUTTON_R2) {
            p.rightKey = down ? 255 : 0;
        } else {
            int bit = button(code);
            if (bit == 0) return false;
            p.buttons = down ? p.buttons | bit : p.buttons & ~bit;
        }
        send(p);
        return true;
    }

    private static int button(int code) {
        switch (code) {
            case KeyEvent.KEYCODE_DPAD_UP: return UP;
            case KeyEvent.KEYCODE_DPAD_DOWN: return DOWN;
            case KeyEvent.KEYCODE_DPAD_LEFT: return LEFT;
            case KeyEvent.KEYCODE_DPAD_RIGHT: return RIGHT;
            case KeyEvent.KEYCODE_BUTTON_START: return 0x10;
            case KeyEvent.KEYCODE_BUTTON_SELECT: return 0x20;
            case KeyEvent.KEYCODE_BUTTON_THUMBL: return 0x40;
            case KeyEvent.KEYCODE_BUTTON_THUMBR: return 0x80;
            case KeyEvent.KEYCODE_BUTTON_L1: return 0x100;
            case KeyEvent.KEYCODE_BUTTON_R1: return 0x200;
            case KeyEvent.KEYCODE_BUTTON_MODE: return 0x400;
            case KeyEvent.KEYCODE_BUTTON_A: return 0x1000;
            case KeyEvent.KEYCODE_BUTTON_B: return 0x2000;
            case KeyEvent.KEYCODE_BUTTON_X: return 0x4000;
            case KeyEvent.KEYCODE_BUTTON_Y: return 0x8000;
            default: return 0;
        }
    }

    /** A gamepad's sticks, triggers or d-pad moving; false for anything else. */
    boolean motion(MotionEvent e) {
        Pad p = e.isFromSource(InputDevice.SOURCE_JOYSTICK) ? find(e.getDeviceId()) : null;
        if (p == null) return false;
        p.axes[0] = trigger(e, MotionEvent.AXIS_LTRIGGER, MotionEvent.AXIS_BRAKE);
        p.axes[1] = trigger(e, MotionEvent.AXIS_RTRIGGER, MotionEvent.AXIS_GAS);
        // Down is positive here, up on the host.
        p.axes[2] = stick(e.getAxisValue(MotionEvent.AXIS_X));
        p.axes[3] = stick(-e.getAxisValue(MotionEvent.AXIS_Y));
        p.axes[4] = stick(e.getAxisValue(MotionEvent.AXIS_Z));
        p.axes[5] = stick(-e.getAxisValue(MotionEvent.AXIS_RZ));
        float x = e.getAxisValue(MotionEvent.AXIS_HAT_X), y = e.getAxisValue(MotionEvent.AXIS_HAT_Y);
        p.hat = (y < -0.5f ? UP : y > 0.5f ? DOWN : 0) | (x < -0.5f ? LEFT : x > 0.5f ? RIGHT : 0);
        send(p);
        return true;
    }

    private static int trigger(MotionEvent e, int axis, int other) {
        float v = Math.max(e.getAxisValue(axis), e.getAxisValue(other));
        return Math.round(Math.max(0, Math.min(1, v)) * 255);
    }

    private static int stick(float v) {
        return Math.round(Math.max(-1, Math.min(1, v)) * 32767);
    }
}
