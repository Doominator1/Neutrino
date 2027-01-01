package dev.neutrino.client;

import android.app.Activity;
import android.graphics.Insets;
import android.graphics.drawable.GradientDrawable;
import android.text.TextUtils;
import android.view.Gravity;
import android.view.WindowInsets;
import android.view.animation.DecelerateInterpolator;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;
import java.io.File;
import java.io.IOException;
import java.util.List;

/**
 * The menu over a session: Disconnect and every setting, in a sheet at the
 * side with the stream still in view. A tap beside it closes it. It exists
 * only while it's open.
 */
final class SessionMenu extends FrameLayout {
    private static final long SLIDE_MS = 200;

    private final Ui ui;
    private final LinearLayout sheet;
    final SettingsPanel panel;

    SessionMenu(Activity a, Settings settings, String host, List<File> clipboard, Runnable onDisconnect, Runnable onClose) {
        super(a);
        ui = new Ui(a);
        setBackgroundColor(0x33000000);
        setOnClickListener(v -> onClose.run());

        sheet = new LinearLayout(a);
        sheet.setOrientation(LinearLayout.VERTICAL);
        GradientDrawable shape = new GradientDrawable();
        shape.setColor(a.getColor(R.color.surface));
        int r = ui.dp(28);
        shape.setCornerRadii(new float[] {r, r, 0, 0, 0, 0, r, r});
        sheet.setBackground(shape);
        sheet.setClipToOutline(true);
        // Taps between its controls stay in it, and keys go to it.
        sheet.setClickable(true);
        sheet.setFocusableInTouchMode(true);
        addView(sheet, new LayoutParams(0, -1, Gravity.RIGHT));

        LinearLayout head = new LinearLayout(a);
        head.setGravity(Gravity.CENTER_VERTICAL);
        head.setPadding(ui.dp(32), ui.dp(12), ui.dp(16), ui.dp(4));
        TextView name = ui.text(host, 16, R.color.on_surface);
        name.setSingleLine(true);
        name.setEllipsize(TextUtils.TruncateAt.MIDDLE);
        head.addView(name, new LinearLayout.LayoutParams(0, -2, 1));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(-2, -2);
        lp.leftMargin = ui.dp(12);
        head.addView(ui.button("Disconnect", 40, 14, R.color.primary, R.color.on_primary, onDisconnect), lp);
        sheet.addView(head);

        LinearLayout col = new LinearLayout(a);
        col.setOrientation(LinearLayout.VERTICAL);
        col.setPadding(ui.dp(16), 0, ui.dp(16), ui.dp(24));
        if (!clipboard.isEmpty()) addClipboard(a, col, clipboard);
        panel = new SettingsPanel(a, settings);
        panel.addTo(col);
        ScrollView scroll = new ScrollView(a);
        scroll.addView(col);
        sheet.addView(scroll, new LinearLayout.LayoutParams(-1, 0, 1));

        setOnApplyWindowInsetsListener((v, insets) -> {
            Insets i = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
            sheet.setPadding(0, i.top, i.right, i.bottom);
            return insets;
        });
    }

    /** What was last copied on the host, for keeping. It can be pasted in other apps without this. */
    private void addClipboard(Activity a, LinearLayout col, List<File> files) {
        LinearLayout card = ui.card(col, "Copied on the host");
        LinearLayout row = new LinearLayout(a);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(ui.dp(16), ui.dp(4), ui.dp(16), ui.dp(12));
        TextView name = ui.text(files.size() == 1 ? files.get(0).getName() : files.size() + " items", 16, R.color.on_surface);
        name.setSingleLine(true);
        name.setEllipsize(TextUtils.TruncateAt.MIDDLE);
        row.addView(name, new LinearLayout.LayoutParams(0, -2, 1));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(-2, -2);
        lp.leftMargin = ui.dp(12);
        row.addView(ui.button("Save to Downloads", 40, 14, R.color.secondary_container, R.color.on_secondary_container,
                () -> new Thread(() -> {
                    String said = "Saved to Downloads";
                    try {
                        ClipboardSync.save(a, files);
                    } catch (IOException | RuntimeException e) {
                        said = "Couldn't save to Downloads";
                    }
                    String text = said;
                    a.runOnUiThread(() -> Toast.makeText(a, text, Toast.LENGTH_SHORT).show());
                }, "save").start()), lp);
        card.addView(row);
    }

    @Override
    protected void onMeasure(int widthSpec, int heightSpec) {
        int w = MeasureSpec.getSize(widthSpec);
        sheet.getLayoutParams().width = Math.min(ui.dp(400), w * 85 / 100) + sheet.getPaddingRight();
        super.onMeasure(widthSpec, heightSpec);
    }

    void open(FrameLayout over) {
        over.addView(this, new LayoutParams(-1, -1));
        requestApplyInsets();
        sheet.requestFocus();
        setAlpha(0);
        animate().alpha(1).setDuration(SLIDE_MS);
        sheet.setTranslationX(ui.dp(400));
        sheet.animate().translationX(0).setDuration(SLIDE_MS).setInterpolator(new DecelerateInterpolator());
    }

    void close() {
        ((FrameLayout) getParent()).removeView(this);
    }
}
