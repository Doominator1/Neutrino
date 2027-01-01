package dev.neutrino.client;

import android.Manifest;
import android.content.Context;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.graphics.Point;
import android.view.Display;
import android.view.WindowManager;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/** What the settings screen controls, kept in SharedPreferences. Same settings as the Mac app. */
final class Settings {
    static final int[] FRAME_RATES = {24, 30, 45, 60, 75, 90, 100, 120, 144, 165, 180, 240, 360};
    static final int DYNAMIC_BITRATE = 0, UNLIMITED_BITRATE = 65535;
    static final int[] BITRATES = {DYNAMIC_BITRATE, 1, 2, 3, 5, 8, 10, 15, 20, 30, 50, 75, 100, 150, 200, 300, 500,
            750, 1000, UNLIMITED_BITRATE};
    /** How long each side holds what the other sends, in ms. 0 shows video as it comes and holds
     *  audio for as long as it lately needed. */
    static final int[] CLIENT_VIDEO_BUFFERS = {0, 10, 20, 30, 50}, CLIENT_AUDIO_BUFFERS = {0, 30, 60, 100, 200},
            HOST_VIDEO_BUFFERS = {0, 30, 60, 100, 200}, HOST_AUDIO_BUFFERS = {0, 30, 60, 100, 200};
    /** Common sizes, grouped by aspect ratio. */
    static final int[][] RESOLUTIONS = {
            {1280, 720}, {1600, 900}, {1920, 1080}, {2560, 1440}, {3200, 1800}, {3840, 2160},
            {1280, 800}, {1440, 900}, {1680, 1050}, {1920, 1200}, {2560, 1600}, {2880, 1800},
            {2560, 1080}, {3440, 1440}, {3840, 1600},
            {3840, 1080}, {5120, 1440},
            {1024, 768}, {1600, 1200},
    };
    static final int STATS_OFF = 0, STATS_COMPACT = 1, STATS_FULL = 2;

    private final SharedPreferences p;
    private final Context context;

    Settings(Context c) {
        context = c.getApplicationContext();
        p = context.getSharedPreferences("neutrino", Context.MODE_PRIVATE);
        // The host known from before there was a list.
        if (!p.contains("savedHosts")) p.edit().putString("savedHosts", host()).apply();
    }

    /** Hears of every change, whoever made it. Keep a reference to `l`: Android doesn't. */
    void observe(SharedPreferences.OnSharedPreferenceChangeListener l) { p.registerOnSharedPreferenceChangeListener(l); }
    void unobserve(SharedPreferences.OnSharedPreferenceChangeListener l) { p.unregisterOnSharedPreferenceChangeListener(l); }

    /** The menu over a session has been opened before, so it needs no introduction. */
    boolean menuFound() { return p.getBoolean("menuFound", false); }
    void setMenuFound() { p.edit().putBoolean("menuFound", true).apply(); }

    String host() { return p.getString("host", ""); }
    void setHost(String v) { p.edit().putString("host", v).apply(); }

    /** Every host Connect was tapped for, the latest first. */
    List<String> savedHosts() {
        String s = p.getString("savedHosts", "");
        return s.isEmpty() ? new ArrayList<>() : new ArrayList<>(Arrays.asList(s.split("\n")));
    }
    void saveHost(String v) {
        List<String> all = savedHosts();
        all.remove(v);
        all.add(0, v);
        setSavedHosts(all);
    }
    void removeHost(String v) {
        List<String> all = savedHosts();
        all.remove(v);
        setSavedHosts(all);
    }
    private void setSavedHosts(List<String> all) { p.edit().putString("savedHosts", String.join("\n", all)).apply(); }

    /** "host", "device" or "WxH". */
    String resolution() { return p.getString("resolution", "host"); }
    void setResolution(String v) { p.edit().putString("resolution", v).apply(); }

    int fps() {
        int v = p.getInt("fps", nearestRate(deviceRefresh()));
        for (int r : FRAME_RATES) if (r == v) return v;
        return 60;
    }
    void setFps(int v) { p.edit().putInt("fps", v).apply(); }

    int maxBitrate() { return p.getInt("maxBitrate", DYNAMIC_BITRATE); }
    void setMaxBitrate(int v) { p.edit().putInt("maxBitrate", v).apply(); }

    boolean hideScreen() { return p.getBoolean("hideScreen", true); }
    void setHideScreen(boolean v) { p.edit().putBoolean("hideScreen", v).apply(); }

    boolean muteHost() { return p.getBoolean("muteHost", true); }
    void setMuteHost(boolean v) { p.edit().putBoolean("muteHost", v).apply(); }

    boolean minimizeOnDisconnect() { return p.getBoolean("minimizeOnDisconnect", false); }
    void setMinimizeOnDisconnect(boolean v) { p.edit().putBoolean("minimizeOnDisconnect", v).apply(); }

    /** Let the host use this device's microphone and camera (off without the permission for them). */
    boolean mic() { return p.getBoolean("mic", false) && allowed(Manifest.permission.RECORD_AUDIO); }
    void setMic(boolean v) { p.edit().putBoolean("mic", v).apply(); }

    boolean camera() { return p.getBoolean("camera", false) && allowed(Manifest.permission.CAMERA); }
    void setCamera(boolean v) { p.edit().putBoolean("camera", v).apply(); }

    boolean allowed(String permission) {
        return context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }

    /** Keep this device's Wi-Fi from saving power during a session. */
    boolean lowLatencyWifi() { return p.getBoolean("lowLatencyWifi", true); }
    void setLowLatencyWifi(boolean v) { p.edit().putBoolean("lowLatencyWifi", v).apply(); }

    /** Draw the host's pointer here, ahead of the picture. */
    boolean localCursor() { return p.getBoolean("localCursor", false); }
    void setLocalCursor(boolean v) { p.edit().putBoolean("localCursor", v).apply(); }

    /** The stream's audio level here, 0..1, apart from the system volume. */
    float volume() { return p.getFloat("volume", 1f); }
    void setVolume(float v) { p.edit().putFloat("volume", v).apply(); }

    int clientVideoBuffer() { return stop(CLIENT_VIDEO_BUFFERS, p.getInt("clientVideoBuffer", 0)); }
    void setClientVideoBuffer(int v) { p.edit().putInt("clientVideoBuffer", v).apply(); }

    int clientAudioBuffer() { return stop(CLIENT_AUDIO_BUFFERS, p.getInt("clientAudioBuffer", 0)); }
    void setClientAudioBuffer(int v) { p.edit().putInt("clientAudioBuffer", v).apply(); }

    int hostVideoBuffer() { return stop(HOST_VIDEO_BUFFERS, p.getInt("hostVideoBuffer", 0)); }
    void setHostVideoBuffer(int v) { p.edit().putInt("hostVideoBuffer", v).apply(); }

    int hostAudioBuffer() { return stop(HOST_AUDIO_BUFFERS, p.getInt("hostAudioBuffer", 0)); }
    void setHostAudioBuffer(int v) { p.edit().putInt("hostAudioBuffer", v).apply(); }

    private static int stop(int[] stops, int v) { return Arrays.binarySearch(stops, v) < 0 ? 0 : v; }

    int[] buffers() { return new int[] {clientVideoBuffer(), clientAudioBuffer(), hostVideoBuffer(), hostAudioBuffer()}; }

    /** Fingers put the pointer where they touch, instead of moving it like a trackpad. */
    boolean touchscreen() { return p.getBoolean("touchscreen", false); }
    void setTouchscreen(boolean v) { p.edit().putBoolean("touchscreen", v).apply(); }

    /** How far the pointer moves for a finger's movement (as a trackpad). */
    float touchSpeed() { return p.getFloat("touchSpeed", 1f); }
    void setTouchSpeed(float v) { p.edit().putFloat("touchSpeed", v).apply(); }

    /** The ⌨ button opens Neutrino's full keyboard instead of the phone's. */
    boolean ownKeyboard() { return p.getBoolean("ownKeyboard", false); }
    void setOwnKeyboard(boolean v) { p.edit().putBoolean("ownKeyboard", v).apply(); }

    /** The ⌨ button's place across and down the room it moves in, 0..1 (default: bottom right). */
    float keyboardButtonX() { return p.getFloat("keyboardButtonX", 1f); }
    float keyboardButtonY() { return p.getFloat("keyboardButtonY", 1f); }
    void setKeyboardButton(float x, float y) { p.edit().putFloat("keyboardButtonX", x).putFloat("keyboardButtonY", y).apply(); }
    boolean keyboardButtonMoved() { return p.contains("keyboardButtonX"); }
    void resetKeyboardButton() { p.edit().remove("keyboardButtonX").remove("keyboardButtonY").apply(); }

    int stats() { return p.getInt("stats", STATS_COMPACT); }
    void setStats(int v) { p.edit().putInt("stats", v).apply(); }

    /** This device's screen in pixels, landscape, even. */
    Point deviceSize() {
        Display d = context.getSystemService(WindowManager.class).getDefaultDisplay();
        Point s = new Point();
        d.getRealSize(s);
        return new Point(Math.max(s.x, s.y) & ~1, Math.min(s.x, s.y) & ~1);
    }

    float deviceRefresh() {
        float best = 0;
        for (Display.Mode m : context.getSystemService(WindowManager.class).getDefaultDisplay().getSupportedModes()) {
            best = Math.max(best, m.getRefreshRate());
        }
        return best;
    }

    static int nearestRate(float hz) {
        int best = 60;
        for (int r : FRAME_RATES) if (Math.abs(r - hz) < Math.abs(best - hz)) best = r;
        return best;
    }

    /** The HELLO config: width, height, Hz, hide, mute, max Mbps, minimize all, mic, camera. */
    int[] streamConfig() {
        int w = 0, h = 0;
        String r = resolution();
        if (r.equals("device")) {
            Point s = deviceSize();
            w = s.x;
            h = s.y;
        } else if (!r.equals("host")) {
            String[] parts = r.split("x");
            w = Integer.parseInt(parts[0]);
            h = Integer.parseInt(parts[1]);
        }
        return new int[] {w, h, fps(), hideScreen() ? 1 : 0, muteHost() ? 1 : 0, maxBitrate(),
                minimizeOnDisconnect() ? 1 : 0, mic() ? 1 : 0, camera() ? 1 : 0};
    }

    static String describe(int w, int h) { return w + "×" + h + " (" + aspect(w, h) + ")"; }

    /** Well-known ratios are named when within 3% (2560×1080 is sold as 21:9). */
    static String aspect(int w, int h) {
        int[][] named = {{4, 3}, {3, 2}, {16, 10}, {16, 9}, {21, 9}, {32, 9}};
        double r = (double) w / h;
        int[] best = named[0];
        for (int[] n : named) if (Math.abs((double) n[0] / n[1] - r) < Math.abs((double) best[0] / best[1] - r)) best = n;
        if (Math.abs((double) best[0] / best[1] - r) / r < 0.03) return best[0] + ":" + best[1];
        int g = gcd(w, h);
        return (w / g) + ":" + (h / g);
    }

    private static int gcd(int a, int b) { return b == 0 ? a : gcd(b, a % b); }

    static String describeBitrate(int v) {
        if (v == DYNAMIC_BITRATE) return "Dynamic";
        if (v == UNLIMITED_BITRATE) return "Unlimited";
        if (v >= 1000) return (v / 1000) + " Gbps";
        return v + " Mbps";
    }
}
