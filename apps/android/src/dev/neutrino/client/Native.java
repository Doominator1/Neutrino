package dev.neutrino.client;

import android.view.Surface;

/** The native half (crates/client-android): one connection per handle. */
final class Native {
    static {
        System.loadLibrary("neutrino_android");
    }

    static final int CONNECTED = 1, DISCONNECTED = 2, ERROR = 3, RECONFIGURED = 4, NOTICE = 5,
            MIC_WANTED = 6, MIC_UNWANTED = 7, CAMERA_WANTED = 8, CAMERA_UNWANTED = 9,
            PASSWORD_NEEDED = 10, PASSWORD_WRONG = 11, NO_PASSWORD = 12;

    /** Called on the native client's own threads. */
    interface Listener {
        /** w, h, hz are the stream the host actually sends (CONNECTED, RECONFIGURED). */
        void onEvent(int kind, int w, int h, int hz, String msg);

        /** Text the host put on its clipboard. */
        void onClipboard(String text);

        /** A PNG the host put on its clipboard. */
        void onClipboardImage(byte[] png);

        /** Copies here of the files and folders the host put on its clipboard. */
        void onClipboardFiles(String[] paths);

        /** How hard gamepad index shakes from now on: its strong and weak motor, 0..255. */
        void onRumble(int index, int strong, int weak);

        /** What the pointer looks like: premultiplied RGBA. */
        void onPointerShape(byte[] rgba, int w, int h, int hotX, int hotY);

        /** Where the pointer's hotspot is in the picture, stream pixels. */
        void onPointer(int x, int y, boolean visible);
    }

    /** Whether the host takes the password, or with null, takes us without one: null if so, or the event
     *  connect would fail with and its message, a space between them. Blocks up to a few seconds. */
    static native String check(String host, int port, String password);

    /** cfg: width, height, refresh Hz, hide host screen, mute host, max Mbps, minimize all, mic, camera.
     *  buffers in ms, 0 the default: client video, client audio, host video, host audio.
     *  Files the host copies are kept in clipboardDir. Without a password (null) the connection isn't encrypted. */
    static native long connect(String host, int port, String password, int[] cfg, float volume, int[] buffers,
            String clipboardDir, Listener listener);

    /** Changes the stream in place: same session, no reconnect. */
    static native void reconfigure(long h, int[] cfg);

    static native void setBuffers(long h, int[] buffers);

    /** Whether the pointer is drawn here, from onPointerShape and onPointer. */
    static native void setLocalPointer(long h, boolean on);

    /** Ends the connection; the handle is dead after. Blocks briefly. */
    static native void disconnect(long h);

    /** The Surface frames are drawn on, or null while there is none. */
    static native void setSurface(long h, Surface surface);

    /** Input events, 6 ints each: kind, down, button, scancode, x, y. */
    static native void sendInput(long h, int[] events);

    /** Gamepad index (0..3): buttons, left and right trigger, left x and y, right x and y, or null once it's gone. */
    static native void sendPad(long h, int index, int[] state);

    /** The microphone's next n samples, 48 kHz mono. */
    static native void sendMic(long h, short[] samples, int n);

    /** False while earlier camera frames are still on their way: then skip this one. */
    static native boolean cameraReady(long h);

    /** One H.264 access unit, parameter sets with every keyframe. False if it couldn't be sent: the next must be a keyframe. */
    static native boolean sendCamera(long h, byte[] frame);

    /** Key and button ups for everything the host holds for us. */
    static native void releaseAll(long h);

    static native void setClipboard(long h, String text);

    static native void setClipboardImage(long h, byte[] png);

    /** Open files and their names; the descriptors belong to the native side from here on. */
    static native void setClipboardFiles(long h, String[] names, int[] fds);

    static native void setVolume(long h, float volume);

    /** 14 values: frames, skipped, decoder resets, resent, duplicates, rtt µs, input µs,
     *  input messages, frames shown, bytes, latency µs, network µs (-1 = unknown), audio buffer ms,
     *  input to picture µs. */
    static native void stats(long h, long[] out);
}
