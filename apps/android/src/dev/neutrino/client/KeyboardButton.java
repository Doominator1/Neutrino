package dev.neutrino.client;

import android.content.Context;
import android.content.res.ColorStateList;
import android.graphics.Color;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewConfiguration;
import android.widget.FrameLayout;
import android.widget.TextView;

/**
 * The ⌨ button over the stream: a tap opens or closes the on-screen
 * keyboard; held down firmly (a long press) it lifts, follows the finger and
 * stays where it's dropped.
 *
 * Its place is kept as a fraction of the room it can move in (0..1 on each
 * axis, inside a margin), so it can never be even partly off screen,
 * whatever the screen size, rotation or keyboard height.
 */
final class KeyboardButton extends TextView {
    private final Settings settings;
    private final Runnable onTap;
    private final int size, margin, slop;
    private float fx, fy;
    private float downX, downY, grabX, grabY;
    private boolean dragging, moved;
    private final Runnable lift = () -> {
        dragging = true;
        performHapticFeedback(HapticFeedbackConstants.LONG_PRESS);
        setAlpha(1f);
    };

    KeyboardButton(Context c, Settings settings, Runnable onTap) {
        super(c);
        this.settings = settings;
        this.onTap = onTap;
        float d = c.getResources().getDisplayMetrics().density;
        size = Math.round(40 * d);
        margin = Math.round(12 * d);
        slop = ViewConfiguration.get(c).getScaledTouchSlop();
        setText("⌨");
        setTextSize(18);
        setTextColor(Color.WHITE);
        setGravity(Gravity.CENTER);
        GradientDrawable circle = new GradientDrawable();
        circle.setShape(GradientDrawable.OVAL);
        circle.setColor(0x4D000000);
        setBackground(new RippleDrawable(ColorStateList.valueOf(0x4DFFFFFF), circle, null));
        setAlpha(0.9f);
        fx = settings.keyboardButtonX();
        fy = settings.keyboardButtonY();
        setLayoutParams(new FrameLayout.LayoutParams(size, size, Gravity.TOP | Gravity.START));
    }

    /** Back to where the settings have it. */
    void reload() {
        fx = settings.keyboardButtonX();
        fy = settings.keyboardButtonY();
        requestLayout();
    }

    /** Puts the button at its place in a parent `w` × `h`; called as the parent measures itself. */
    void place(int w, int h) {
        FrameLayout.LayoutParams lp = (FrameLayout.LayoutParams) getLayoutParams();
        lp.leftMargin = margin + Math.round(fx * Math.max(0, w - size - 2 * margin));
        lp.topMargin = margin + Math.round(fy * Math.max(0, h - size - 2 * margin));
    }

    @Override
    public boolean onTouchEvent(MotionEvent e) {
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                downX = e.getRawX();
                downY = e.getRawY();
                FrameLayout.LayoutParams lp = (FrameLayout.LayoutParams) getLayoutParams();
                grabX = downX - lp.leftMargin;
                grabY = downY - lp.topMargin;
                moved = dragging = false;
                setPressed(true);
                postDelayed(lift, ViewConfiguration.getLongPressTimeout());
                return true;
            case MotionEvent.ACTION_MOVE:
                if (dragging) {
                    follow(e.getRawX() - grabX, e.getRawY() - grabY);
                } else if (Math.hypot(e.getRawX() - downX, e.getRawY() - downY) > slop) {
                    // A slide before the long press: neither a tap nor a drag.
                    moved = true;
                    setPressed(false);
                    removeCallbacks(lift);
                }
                return true;
            case MotionEvent.ACTION_UP:
                removeCallbacks(lift);
                if (dragging) {
                    settings.setKeyboardButton(fx, fy);
                } else if (!moved) {
                    onTap.run();
                }
                dragging = false;
                setPressed(false);
                setAlpha(0.9f);
                return true;
            case MotionEvent.ACTION_CANCEL:
                removeCallbacks(lift);
                if (dragging) settings.setKeyboardButton(fx, fy);
                dragging = false;
                setPressed(false);
                setAlpha(0.9f);
                return true;
        }
        return false;
    }

    /** The button's top left at (left, top) in the parent, clamped to its room. */
    private void follow(float left, float top) {
        View p = (View) getParent();
        int w = p.getWidth(), h = p.getHeight();
        int rw = Math.max(1, w - size - 2 * margin), rh = Math.max(1, h - size - 2 * margin);
        fx = Math.max(0f, Math.min(1f, (left - margin) / rw));
        fy = Math.max(0f, Math.min(1f, (top - margin) / rh));
        requestLayout();
    }
}
