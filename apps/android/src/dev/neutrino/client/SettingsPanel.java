package dev.neutrino.client;

import android.Manifest;
import android.app.Activity;
import android.graphics.Point;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.Spinner;
import android.widget.Switch;
import android.widget.TextView;
import android.widget.Toast;
import java.util.ArrayList;
import java.util.List;

/**
 * Every setting, as cards: on the first screen, and in the menu over a
 * session. It only edits `Settings`; a running session follows those.
 */
final class SettingsPanel {
    private static final String HIDE_NOTE =
            "The host's own screen shows the session too, and the frame rate follows that screen's refresh rate.";
    private static final String KEYBOARD_NOTE =
            "A full PC keyboard: keys hold down for real, several at once. Off, the ⌨ button opens this device's "
            + "keyboard with the PC keys above it. ⇄ on the keys switches between them.";

    /** What fingers do, in pairs: what's different for each choice, then what isn't. */
    private static final String[] TRACKPAD = {"Move the pointer", "Move one finger", "Left click", "Tap"},
            TOUCH = {"Left click", "Tap the spot", "Move the pointer", "Slide one finger"},
            BOTH = {"Drag", "Hold, then move", "Right click", "Two-finger tap",
                    "Right-button drag", "Two-finger hold, then move", "Middle click", "Three-finger tap",
                    "Scroll", "Move two fingers", "Zoom", "Pinch",
                    "Task View / show desktop", "Three-finger swipe up / down",
                    "Switch desktops", "Three-finger swipe sideways"};

    private final Activity activity;
    private final Settings settings;
    private final Ui ui;
    private Spinner fps;
    private Switch hideScreen, mic, camera;
    private Button resetButton;

    SettingsPanel(Activity activity, Settings settings) {
        this.activity = activity;
        this.settings = settings;
        ui = new Ui(activity);
    }

    void addTo(LinearLayout col) {
        LinearLayout stream = ui.card(col, "Stream");
        List<String> resNames = new ArrayList<>();
        List<String> resKeys = new ArrayList<>();
        resNames.add("Host's resolution");
        resKeys.add("host");
        Point d = settings.deviceSize();
        resNames.add("This device (" + Settings.describe(d.x, d.y) + ")");
        resKeys.add("device");
        for (int[] r : Settings.RESOLUTIONS) {
            resNames.add(Settings.describe(r[0], r[1]));
            resKeys.add(r[0] + "x" + r[1]);
        }
        stream.addView(ui.menu("Resolution", resNames, resKeys.indexOf(settings.resolution()),
                i -> settings.setResolution(resKeys.get(i))));
        List<String> rates = new ArrayList<>();
        int fpsAt = 0;
        for (int i = 0; i < Settings.FRAME_RATES.length; i++) {
            rates.add(Settings.FRAME_RATES[i] + " fps");
            if (Settings.FRAME_RATES[i] == settings.fps()) fpsAt = i;
        }
        fps = ui.menu("Max FPS", rates, fpsAt, i -> settings.setFps(Settings.FRAME_RATES[i]));
        stream.addView(fps);
        List<String> bitrates = new ArrayList<>();
        int brAt = 0;
        for (int i = 0; i < Settings.BITRATES.length; i++) {
            bitrates.add(Settings.describeBitrate(Settings.BITRATES[i]));
            if (Settings.BITRATES[i] == settings.maxBitrate()) brAt = i;
        }
        stream.addView(ui.menu("Max bitrate", bitrates, brAt, i -> settings.setMaxBitrate(Settings.BITRATES[i])));

        LinearLayout host = ui.card(col, "Host");
        hideScreen = ui.toggle("Hide host screen", settings.hideScreen(), v -> {
            settings.setHideScreen(v);
            refresh();
        });
        host.addView(hideScreen);
        host.addView(ui.toggle("Mute host speakers", settings.muteHost(), settings::setMuteHost));
        host.addView(ui.toggle("Minimize all on disconnect", settings.minimizeOnDisconnect(), settings::setMinimizeOnDisconnect));

        LinearLayout send = ui.card(col, "Send to the host");
        mic = ui.toggle("Microphone", settings.mic(), v -> settings.setMic(v && allow(mic, Manifest.permission.RECORD_AUDIO)));
        send.addView(mic);
        camera = ui.toggle("Camera", settings.camera(), v -> settings.setCamera(v && allow(camera, Manifest.permission.CAMERA)));
        send.addView(camera);

        LinearLayout touch = ui.card(col, "Touch controls");
        LinearLayout gestures = new LinearLayout(activity);
        gestures.setOrientation(LinearLayout.VERTICAL);
        gestures.setPadding(0, ui.dp(4), 0, ui.dp(4));
        LinearLayout touchSpeed = new LinearLayout(activity);
        touchSpeed.setOrientation(LinearLayout.VERTICAL);
        // 0.25× … 3×, in quarters.
        ui.slider(touchSpeed, "Touch speed", 11, Math.round(settings.touchSpeed() * 4) - 1,
                v -> String.format("%.2f×", (v + 1) / 4f), v -> settings.setTouchSpeed((v + 1) / 4f));
        Runnable show = () -> {
            boolean on = settings.touchscreen();
            gestures.removeAllViews();
            list(gestures, on ? TOUCH : TRACKPAD);
            list(gestures, BOTH);
            if (on) gestures.addView(padded(ui.text("With several fingers, the spot is midway between them.", 14, R.color.on_surface_variant)));
            touchSpeed.setVisibility(on ? View.GONE : View.VISIBLE);
        };
        touch.addView(ui.choice(new String[] {"Trackpad", "Touchscreen"}, settings.touchscreen() ? 1 : 0, v -> {
            settings.setTouchscreen(v == 1);
            show.run();
        }), ui.inset(4));
        touch.addView(gestures);
        touch.addView(touchSpeed);
        show.run();

        LinearLayout keyboard = ui.card(col, "Keyboard");
        keyboard.addView(ui.toggle(ui.twoLines("Use Neutrino's keyboard", KEYBOARD_NOTE), settings.ownKeyboard(), settings::setOwnKeyboard));
        resetButton = ui.button("Reset keyboard button position", 40, 14, R.color.secondary_container,
                R.color.on_secondary_container, () -> {
            settings.resetKeyboardButton();
            refresh();
            Toast.makeText(activity, "Keyboard button position reset", Toast.LENGTH_SHORT).show();
        });
        LinearLayout.LayoutParams lp = ui.inset(4);
        lp.width = ViewGroup.LayoutParams.WRAP_CONTENT;
        lp.bottomMargin = ui.dp(8);
        keyboard.addView(resetButton, lp);

        LinearLayout buffers = ui.card(col, "Buffers");
        ui.stops(buffers, "Client video buffer", "Smooths the host's screen on this device.",
                Settings.CLIENT_VIDEO_BUFFERS, "Off", settings.clientVideoBuffer(), settings::setClientVideoBuffer);
        ui.stops(buffers, "Client audio buffer", "Smooths the host's sound on this device.",
                Settings.CLIENT_AUDIO_BUFFERS, "Dynamic", settings.clientAudioBuffer(), settings::setClientAudioBuffer);
        ui.stops(buffers, "Host video buffer", "Smooths this device's camera on the host.",
                Settings.HOST_VIDEO_BUFFERS, "Off", settings.hostVideoBuffer(), settings::setHostVideoBuffer);
        ui.stops(buffers, "Host audio buffer", "Smooths this device's microphone on the host.",
                Settings.HOST_AUDIO_BUFFERS, "Dynamic", settings.hostAudioBuffer(), settings::setHostAudioBuffer);
        TextView hint = ui.text("Higher is steadier but adds delay.", 14, R.color.on_surface_variant);
        hint.setPadding(ui.dp(16), ui.dp(8), ui.dp(16), ui.dp(8));
        buffers.addView(hint);

        LinearLayout here = ui.card(col, "This device");
        here.addView(ui.toggle(ui.twoLines("Low-latency Wi-Fi", "Keeps Wi-Fi from saving power while connected. Uses more battery."),
                settings.lowLatencyWifi(), settings::setLowLatencyWifi));
        here.addView(ui.toggle(ui.twoLines("Local cursor", "The pointer moves instantly, slightly ahead of what it drags or points at."),
                settings.localCursor(), settings::setLocalCursor));
        ui.slider(here, "Volume", 100, Math.round(settings.volume() * 100), v -> v + "%",
                v -> settings.setVolume(v / 100f));
        TextView stats = ui.text("Stats", 16, R.color.on_surface);
        stats.setPadding(ui.dp(16), ui.dp(12), ui.dp(16), 0);
        here.addView(stats);
        LinearLayout.LayoutParams choices = ui.inset(4);
        choices.bottomMargin = ui.dp(8);
        here.addView(ui.choice(new String[] {"Off", "Compact", "Full"}, settings.stats(), settings::setStats), choices);
        refresh();
    }

    private void list(LinearLayout into, String[] gestures) {
        for (int i = 0; i < gestures.length; i += 2) {
            LinearLayout row = new LinearLayout(activity);
            row.addView(ui.text(gestures[i], 14, R.color.on_surface), new LinearLayout.LayoutParams(0, -2, 1));
            TextView how = ui.text(gestures[i + 1], 14, R.color.on_surface_variant);
            how.setGravity(Gravity.END);
            row.addView(how, new LinearLayout.LayoutParams(0, -2, 1));
            into.addView(padded(row));
        }
    }

    private View padded(View v) {
        v.setPadding(ui.dp(16), ui.dp(4), ui.dp(16), ui.dp(4));
        return v;
    }

    /** Syncs what depends on other settings or a permission. */
    private void refresh() {
        boolean hidden = settings.hideScreen();
        hideScreen.setText(hidden ? "Hide host screen" : ui.twoLines("Hide host screen", HIDE_NOTE));
        // Mirrored, the host's own screen sets the frame rate.
        fps.setEnabled(hidden);
        fps.setAlpha(hidden ? 1f : 0.38f);
        mic.setChecked(settings.mic());
        camera.setChecked(settings.camera());
        resetButton.setEnabled(settings.keyboardButtonMoved());
    }

    /** Whether the permission is there. If not, asks for it and leaves `s` off until it is. */
    private boolean allow(Switch s, String permission) {
        if (settings.allowed(permission)) return true;
        s.setChecked(false);
        activity.requestPermissions(new String[] {permission}, 0);
        return false;
    }

    /** The user answered: the activity passes on what for. */
    void onPermission(String[] permissions) {
        if (permissions.length == 0) return;
        String p = permissions[0];
        if (settings.allowed(p)) {
            if (p.equals(Manifest.permission.CAMERA)) settings.setCamera(true);
            else settings.setMic(true);
            refresh();
        } else if (!activity.shouldShowRequestPermissionRationale(p)) {
            // Android doesn't ask again after a second no.
            Toast.makeText(activity, "Not allowed. Android's settings for Neutrino can change that.", Toast.LENGTH_LONG).show();
        }
    }
}
