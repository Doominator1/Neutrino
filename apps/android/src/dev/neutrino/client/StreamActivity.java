package dev.neutrino.client;

import android.app.Activity;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.graphics.Color;
import android.graphics.Typeface;
import android.net.wifi.WifiManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.OrientationEventListener;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.inputmethod.InputMethodManager;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;
import java.io.File;
import java.io.IOException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;

/**
 * One session: the picture full screen, aspect-fit, with every input going
 * to the host (see `InputView`). On-screen keys take the bottom of the
 * screen and the picture fits in what's left, never behind them. Back opens
 * the menu (`SessionMenu`), and the session follows every setting changed.
 */
public final class StreamActivity extends Activity implements Native.Listener {
    static final String EXTRA_HOST = "host";

    private final Handler main = new Handler(Looper.getMainLooper());
    private Settings settings;
    private long handle;
    private boolean ended;
    /** As it was typed. */
    private String address;
    private Input input;
    private SurfaceView surface;
    private PointerView pointer;
    private InputView inputView;
    private TextView overlay;
    private KeyboardButton keyboardButton;
    private FrameLayout screen;
    private LinearLayout root;
    /** Null while closed. */
    private SessionMenu menu;
    private boolean recapture;
    /** What the session runs with. */
    private int[] streamConfig, buffers;
    private final SharedPreferences.OnSharedPreferenceChangeListener changed = (p, key) -> applySettings();
    private Stage stage;
    private KeysView keys;
    /** Neutrino's own keyboard is open (the phone's is open when Android says so). */
    private boolean ownOpen;
    private Microphone microphone;
    private Camera camera;
    private Gamepads gamepads;
    private WifiManager.WifiLock lowLatency;
    /** Connected and on screen, with an app on the host using it: the microphone and camera are only sent then. */
    private boolean connected, visible, micWanted, cameraWanted;
    private int streamW, streamH, streamHz;
    /** What the host last said it can't do, and until when it's shown. */
    private String notice = "";
    private long noticeUntil;
    private String state = "Connecting…";
    private OrientationEventListener turned;
    private boolean captured;
    private ClipboardSync clipboard;
    private final long[] stats = new long[14];
    private long lastShown, lastBytes, lastStatsAt;
    private String fpsText = "", rateText = "";

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        settings = new Settings(this);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        WindowManager.LayoutParams lp = getWindow().getAttributes();
        lp.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
        lp.preferredRefreshRate = settings.deviceRefresh();
        getWindow().setAttributes(lp);
        // Android reports how tall its keyboard is and leaves the layout to us.
        getWindow().setDecorFitsSystemWindows(false);

        address = getIntent().getStringExtra(EXTRA_HOST);
        HostAddress host = HostAddress.parse(address);
        streamConfig = settings.streamConfig();
        buffers = settings.buffers();
        handle = Native.connect(host.host, host.port, new Passwords(this).get(host), streamConfig,
                settings.volume(), buffers, ClipboardFiles.folder(this).getPath(), this);
        clipboard = new ClipboardSync(this, handle);
        input = new Input(handle, this::releaseCapture);

        root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setBackgroundColor(Color.BLACK);
        stage = new Stage();
        root.addView(stage, new LinearLayout.LayoutParams(-1, 0, 1));
        surface = new SurfaceView(this);
        surface.getHolder().addCallback(new SurfaceHolder.Callback() {
            @Override public void surfaceCreated(SurfaceHolder h) { Native.setSurface(handle, h.getSurface()); }
            // A new size keeps the same Surface: the decoder carries on.
            @Override public void surfaceChanged(SurfaceHolder h, int f, int w, int hh) {}
            @Override public void surfaceDestroyed(SurfaceHolder h) { Native.setSurface(handle, null); }
        });
        stage.addView(surface, new FrameLayout.LayoutParams(1, 1, Gravity.CENTER));
        pointer = new PointerView(this);
        stage.addView(pointer, new FrameLayout.LayoutParams(1, 1, Gravity.CENTER));
        inputView = new InputView(this, input, new InputView.Listener() {
            @Override public void onCapture(boolean c) {
                captured = c;
                if (!c) keys.releaseAll();
                if (c) toast("Mouse captured · Ctrl+Alt+Shift releases it");
                refreshOverlay();
            }

            @Override public void onFinger() {
                showKeyboardButton(true);
            }

            @Override public boolean onHardwareKey(KeyEvent e) {
                return hostKey(e);
            }
        });
        stage.addView(inputView, new FrameLayout.LayoutParams(-1, -1));

        overlay = new TextView(this);
        overlay.setTypeface(Typeface.MONOSPACE);
        overlay.setTextSize(11);
        overlay.setTextColor(Color.WHITE);
        overlay.setBackgroundColor(0xA6000000);
        int pad = dp(8);
        overlay.setPadding(pad, pad / 2, pad, pad / 2);
        FrameLayout.LayoutParams olp = new FrameLayout.LayoutParams(-2, -2, Gravity.TOP | Gravity.START);
        olp.setMargins(dp(12), dp(12), dp(12), 0);
        stage.addView(overlay, olp);

        keyboardButton = new KeyboardButton(this, settings, this::toggleKeyboard);
        stage.addView(keyboardButton);

        keys = new KeysView(this, input, this::switchKeyboard);
        root.addView(keys, new LinearLayout.LayoutParams(-1, -2));

        // Everything sits above the phone's keyboard and, upright, below a
        // camera cutout; the keys are clear of one on any side.
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            int ime = insets.getInsets(WindowInsets.Type.ime()).bottom;
            android.graphics.Insets cut = insets.getInsets(WindowInsets.Type.displayCutout());
            v.setPadding(0, cut.top, 0, ime);
            keys.setPadding(cut.left, 0, cut.right, ime > 0 ? 0 : cut.bottom);
            updateKeys();
            return insets;
        });
        screen = new FrameLayout(this);
        screen.addView(root);
        setContentView(screen);
        inputView.requestFocus();
        immersive();
        turned = new Turned();
        turned.enable();
        // Android itself holds it only while this is on screen.
        lowLatency = getSystemService(WifiManager.class)
                .createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "Neutrino");
        lowLatency.setReferenceCounted(false);
        settings.observe(changed);
        applySettings();
        main.post(this::tick);
        if (handle == 0) end("Couldn't start the connection.", true);
    }

    /** Brings the session in line with the settings; what hasn't changed costs nothing. */
    private void applySettings() {
        if (ended || handle == 0) return;
        int[] config = settings.streamConfig(), held = settings.buffers();
        if (!Arrays.equals(config, streamConfig)) Native.reconfigure(handle, streamConfig = config);
        if (!Arrays.equals(held, buffers)) Native.setBuffers(handle, buffers = held);
        Native.setVolume(handle, settings.volume());
        Native.setLocalPointer(handle, settings.localCursor());
        inputView.fingers.setTouchscreen(settings.touchscreen());
        inputView.fingers.setSpeed(settings.touchSpeed());
        keyboardButton.reload();
        if (settings.lowLatencyWifi()) lowLatency.acquire();
        else lowLatency.release();
        updateDevices();
        refreshOverlay();
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private void immersive() {
        WindowInsetsController c = getWindow().getInsetsController();
        if (c == null) return;
        c.hide(WindowInsets.Type.systemBars());
        c.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
    }

    /**
     * A session starts in landscape however the device is held. Once it's
     * held that way too, Android's own auto-rotate takes over (handing over
     * any sooner would turn the picture straight back); with auto-rotate off
     * it stays in landscape.
     */
    private final class Turned extends OrientationEventListener {
        /** Long enough for Android to have noticed the turn as well. */
        private static final long SETTLED_MS = 1000;
        private boolean settling;
        private final Runnable handOver = () -> {
            disable();
            setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_USER);
        };

        Turned() {
            super(StreamActivity.this);
        }

        @Override
        public void onOrientationChanged(int degrees) {
            boolean auto = android.provider.Settings.System.getInt(getContentResolver(),
                    android.provider.Settings.System.ACCELEROMETER_ROTATION, 0) != 0;
            int held = (360 - degrees + 45) / 90 % 4;
            boolean asShown = degrees != ORIENTATION_UNKNOWN && held == getDisplay().getRotation();
            if (settling == (auto && asShown)) return;
            settling = !settling;
            if (settling) main.postDelayed(handOver, SETTLED_MS);
            else main.removeCallbacks(handOver);
        }
    }

    /** Where the picture goes: everything above the keys. The picture is aspect-fit in it, input takes all of it. */
    private final class Stage extends FrameLayout {
        Stage() {
            super(StreamActivity.this);
        }

        /** Children are sized for this very pass, so none is ever drawn at a stale size. */
        @Override
        protected void onMeasure(int widthSpec, int heightSpec) {
            int w = MeasureSpec.getSize(widthSpec), h = MeasureSpec.getSize(heightSpec);
            if (w > 0 && h > 0) {
                keyboardButton.place(w, h);
                if (streamW > 0 && streamH > 0) {
                    float s = Math.min((float) w / streamW, (float) h / streamH);
                    LayoutParams lp = (LayoutParams) surface.getLayoutParams();
                    lp.width = Math.max(1, Math.round(streamW * s));
                    lp.height = Math.max(1, Math.round(streamH * s));
                    LayoutParams over = (LayoutParams) pointer.getLayoutParams();
                    over.width = lp.width;
                    over.height = lp.height;
                    inputView.fingers.setPicture((w - lp.width) / 2, (h - lp.height) / 2, lp.width, lp.height, 1 / s);
                }
            }
            super.onMeasure(widthSpec, heightSpec);
        }
    }

    // ---- native events (any thread)

    @Override
    public void onEvent(int kind, int w, int h, int hz, String msg) {
        main.post(() -> {
            if (ended) return;
            switch (kind) {
                case Native.CONNECTED:
                case Native.RECONFIGURED:
                    streamW = w;
                    streamH = h;
                    streamHz = hz;
                    pointer.setStreamWidth(w);
                    state = "";
                    connected = true;
                    if (kind == Native.CONNECTED && !settings.menuFound()) toast("Back opens the menu");
                    updateDevices();
                    if (kind == Native.CONNECTED && hasWindowFocus()) clipboard.check();
                    stage.requestLayout();
                    refreshOverlay();
                    break;
                case Native.NOTICE:
                    notice = msg;
                    noticeUntil = System.currentTimeMillis() + 10_000;
                    refreshOverlay();
                    break;
                case Native.MIC_WANTED:
                case Native.MIC_UNWANTED:
                    micWanted = kind == Native.MIC_WANTED;
                    updateDevices();
                    break;
                case Native.CAMERA_WANTED:
                case Native.CAMERA_UNWANTED:
                    cameraWanted = kind == Native.CAMERA_WANTED;
                    updateDevices();
                    break;
                case Native.DISCONNECTED:
                    end("Disconnected.", false);
                    break;
                case Native.PASSWORD_NEEDED:
                case Native.PASSWORD_WRONG:
                    MainActivity.locked = true;
                    end(msg, kind == Native.PASSWORD_WRONG);
                    break;
                case Native.NO_PASSWORD:
                case Native.ERROR:
                    end(msg, true);
                    break;
            }
        });
    }

    @Override
    public void onClipboard(String text) {
        main.post(() -> clipboard.receivedText(text));
    }

    @Override
    public void onClipboardImage(byte[] png) {
        try {
            List<File> image = Collections.singletonList(ClipboardSync.keep(this, png));
            main.post(() -> clipboard.receivedFiles(image));
        } catch (IOException e) {
            main.post(() -> toast("Couldn't keep the host's image"));
        }
    }

    @Override
    public void onClipboardFiles(String[] paths) {
        List<File> files = new ArrayList<>();
        for (String p : paths) files.add(new File(p));
        main.post(() -> clipboard.receivedFiles(files));
    }

    @Override
    public void onRumble(int index, int strong, int weak) {
        main.post(() -> {
            if (gamepads != null && !ended) gamepads.rumble(index, strong, weak);
        });
    }

    @Override
    public void onPointerShape(byte[] rgba, int w, int h, int hotX, int hotY) {
        main.post(() -> pointer.setShape(rgba, w, h, hotX, hotY));
    }

    @Override
    public void onPointer(int x, int y, boolean visible) {
        if (main.getLooper().isCurrentThread()) pointer.move(x, y, visible);
        else main.post(() -> pointer.move(x, y, visible));
    }

    /** Sends the gamepads, and the microphone and camera while the host uses them. */
    private void updateDevices() {
        boolean sendMic = connected && visible && micWanted && settings.mic();
        boolean sendCamera = connected && visible && cameraWanted && settings.camera();
        if (sendMic && microphone == null) microphone = new Microphone(handle, () -> failed("microphone"));
        if (!sendMic && microphone != null) {
            microphone.stop();
            microphone = null;
        }
        if (sendCamera && camera == null) camera = new Camera(this, handle, () -> failed("camera"));
        if (!sendCamera && camera != null) {
            camera.stop();
            camera = null;
        }
        if (connected && gamepads == null) gamepads = new Gamepads(this, handle);
    }

    private void failed(String device) {
        main.post(() -> toast("Couldn't use this device's " + device));
    }

    // ---- lifecycle

    private void end(String message, boolean error) {
        if (ended) return;
        ended = true;
        MainActivity.lastMessage = message;
        MainActivity.lastWasError = error;
        finish();
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        ended = true;
        turned.disable();
        settings.unobserve(changed);
        lowLatency.release();
        main.removeCallbacksAndMessages(null);
        long h = handle;
        handle = 0;
        input.close();
        clipboard.close();
        if (gamepads != null) gamepads.stop();
        // Disconnecting joins the client's threads: not on the UI thread.
        new Thread(() -> Native.disconnect(h), "disconnect").start();
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (!focused) {
            keys.releaseAll();
            input.releaseAll();
            if (gamepads != null) gamepads.release();
            return;
        }
        immersive();
        if (menu == null) inputView.requestFocus();
        if (connected) clipboard.check();
    }

    @Override
    protected void onStart() {
        super.onStart();
        visible = true;
        updateDevices();
    }

    @Override
    protected void onStop() {
        super.onStop();
        visible = false;
        updateDevices();
    }

    @Override
    protected void onResume() {
        super.onResume();
        requestMetaKey(true);
    }

    @Override
    protected void onPause() {
        super.onPause();
        requestMetaKey(false);
        keys.releaseAll();
        input.releaseAll();
    }

    /**
     * Android keeps the Meta (Win) key for itself: alone it goes home. Samsung
     * phones (and DeX) let the app in front ask for it instead, through
     * SemWindowManager; elsewhere the key stays Android's.
     */
    private void requestMetaKey(boolean request) {
        try {
            Class<?> c = Class.forName("com.samsung.android.view.SemWindowManager");
            Object manager = c.getMethod("getInstance").invoke(null);
            c.getDeclaredMethod("requestMetaKeyEvent", android.content.ComponentName.class, boolean.class)
                    .invoke(manager, getComponentName(), request);
        } catch (ReflectiveOperationException | RuntimeException e) {
            android.util.Log.i("Neutrino", "Meta key stays with the system: " + e);
        }
    }

    // ---- keys

    @Override
    public boolean dispatchKeyEvent(KeyEvent e) {
        // A mouse's right button arrives as Back while it isn't captured.
        if (e.getKeyCode() == KeyEvent.KEYCODE_BACK && e.isFromSource(android.view.InputDevice.SOURCE_MOUSE)) {
            if (e.getAction() == KeyEvent.ACTION_DOWN && menu == null) inputView.requestPointerCapture();
            return true;
        }
        return hostKey(e) || super.dispatchKeyEvent(e);
    }

    /** Gamepad and keyboard keys go to the host; false for the ones that are this device's, as all are in the menu. */
    private boolean hostKey(KeyEvent e) {
        if (menu != null) return false;
        if (gamepads != null && gamepads.key(e)) return true;
        // Typing on a real keyboard: Neutrino's own closes, and the ⌨ button
        // goes until a finger is back on the screen.
        if (InputView.fromKeyboard(e)) {
            showKeyboardButton(false);
            openOwnKeyboard(false);
        }
        return input.key(e);
    }

    @Override
    public boolean dispatchGenericMotionEvent(MotionEvent e) {
        return menu == null && gamepads != null && gamepads.motion(e) || super.dispatchGenericMotionEvent(e);
    }

    @Override
    public void onBackPressed() {
        if (ownOpen) {
            openOwnKeyboard(false);
            return;
        }
        if (menu == null) openMenu();
        else closeMenu();
    }

    private void openMenu() {
        settings.setMenuFound();
        recapture = captured;
        releaseCapture();
        keys.releaseAll();
        if (gamepads != null) gamepads.release();
        menu = new SessionMenu(this, settings, address, clipboard.received(), () -> end("Disconnected.", false), this::closeMenu);
        menu.open(screen);
    }

    private void closeMenu() {
        menu.close();
        menu = null;
        inputView.requestFocus();
        if (recapture) inputView.requestPointerCapture();
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        if (menu != null) menu.panel.onPermission(permissions);
        applySettings();
    }

    private void releaseCapture() {
        inputView.releasePointerCapture();
        input.releaseAll();
    }

    private void showKeyboardButton(boolean show) {
        int v = show ? View.VISIBLE : View.GONE;
        if (keyboardButton.getVisibility() != v) keyboardButton.setVisibility(v);
    }

    /** The ⌨ button: opens or closes the keyboard the settings choose. */
    private void toggleKeyboard() {
        if (ownOpen) openOwnKeyboard(false);
        else if (phoneKeyboardOpen()) openPhoneKeyboard(false);
        else if (settings.ownKeyboard()) openOwnKeyboard(true);
        else openPhoneKeyboard(true);
    }

    /** ⇄: from one keyboard to the other, and that one from now on. */
    private void switchKeyboard() {
        boolean own = !ownOpen;
        settings.setOwnKeyboard(own);
        openPhoneKeyboard(!own);
        openOwnKeyboard(own);
    }

    private boolean phoneKeyboardOpen() {
        WindowInsets insets = root.getRootWindowInsets();
        return insets != null && insets.isVisible(WindowInsets.Type.ime());
    }

    private void openPhoneKeyboard(boolean open) {
        InputMethodManager imm = getSystemService(InputMethodManager.class);
        inputView.requestFocus();
        if (open) imm.showSoftInput(inputView, InputMethodManager.SHOW_IMPLICIT);
        else imm.hideSoftInputFromWindow(inputView.getWindowToken(), 0);
    }

    private void openOwnKeyboard(boolean open) {
        if (ownOpen == open) return;
        ownOpen = open;
        updateKeys();
    }

    /** The keys that belong on screen: the full keyboard, the PC rows over the phone's, or none. */
    private void updateKeys() {
        if (ownOpen) {
            keys.show(true);
        } else if (phoneKeyboardOpen()) {
            // The phone's keyboard makes its own capitals.
            if (keys.getVisibility() != View.VISIBLE && input.capsLock()) input.setCapsLock(false);
            keys.show(false);
        } else {
            keys.hide();
        }
    }

    private void toast(String s) {
        Toast.makeText(this, s, Toast.LENGTH_SHORT).show();
    }

    // ---- stats overlay

    private void tick() {
        if (ended) return;
        refreshOverlay();
        main.postDelayed(this::tick, 250);
    }

    private void refreshOverlay() {
        int mode = settings.stats();
        if (handle == 0) return;
        Native.stats(handle, stats);
        long now = System.nanoTime();
        if (now - lastStatsAt >= 1_000_000_000L) {
            double secs = lastStatsAt == 0 ? 1 : (now - lastStatsAt) / 1e9;
            fpsText = Math.round((stats[8] - lastShown) / secs) + " fps";
            rateText = String.format("%.1f Mbps", (stats[9] - lastBytes) * 8 / secs / 1e6);
            lastShown = stats[8];
            lastBytes = stats[9];
            lastStatsAt = now;
        }
        StringBuilder s = new StringBuilder();
        if (!state.isEmpty()) {
            s.append(state);
        } else if (mode != Settings.STATS_OFF) {
            // From an input here to its result on this screen.
            s.append(ms(stats[10] < 0 || stats[13] < 0 ? -1 : stats[13] + stats[10])).append(" ms · ").append(fpsText).append(" · ").append(rateText);
            if (mode == Settings.STATS_FULL) {
                s.append("\nrtt ").append(ms(stats[5])).append(" ms · network ").append(ms(stats[11]))
                        .append(" ms · input ").append(ms(stats[6])).append(" ms");
                s.append("\ninput to picture ").append(ms(stats[13])).append(" ms · picture to screen ")
                        .append(ms(stats[10])).append(" ms");
                s.append("\nresent ").append(stats[3]).append(" · dup ").append(stats[4]).append(" · skipped ")
                        .append(stats[1]).append(" · resets ").append(stats[2]).append(" · audio buffer ").append(stats[12]).append(" ms");
                s.append("\n").append(streamW).append("×").append(streamH).append("@").append(streamHz);
            }
        }
        if (!captured && state.isEmpty() && mode == Settings.STATS_FULL) s.append("\nClick a mouse to capture it · Back opens the menu");
        if (System.currentTimeMillis() < noticeUntil) s.append(s.length() == 0 ? "" : "\n").append(notice);
        overlay.setText(s);
        overlay.setVisibility(s.length() == 0 ? View.GONE : View.VISIBLE);
    }

    private static String ms(long us) {
        return us < 0 ? "—" : String.format("%.1f", us / 1000.0);
    }
}
