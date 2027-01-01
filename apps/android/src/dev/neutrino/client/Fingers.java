package dev.neutrino.client;

import android.graphics.RectF;
import android.view.HapticFeedbackConstants;
import android.view.MotionEvent;
import android.view.VelocityTracker;
import android.view.View;
import android.widget.OverScroller;

/**
 * Fingers on the stream. As a trackpad, a finger moves the pointer from
 * where it is; as a touchscreen (`setTouchscreen`), the pointer is where the
 * finger is, or midway between several.
 *
 * Everything else is the same in both. A tap clicks the moment a finger
 * lifts: one finger left, two right, three middle. Holding still presses the
 * button for real (two fingers: the right one) until the fingers lift, so
 * moving then drags. Two fingers scroll or pinch and three swipe, whichever
 * the movement shows first; it stays that until every finger is up. Nothing
 * waits to see what comes next.
 */
final class Fingers {
    private static final long HOLD_MS = 350, STOPPED_MS = 50;
    /** A tap this soon after another, and this near (dp), is on the same spot: Windows wants double clicks exact. */
    private static final long AGAIN_MS = 300;
    private static final float AGAIN = 24;
    /** How far outside the picture (dp) a finger still means its edge. */
    private static final float MARGIN = 24;
    /** Wheel units (1/120 notch) per dp of two-finger movement. */
    private static final float WHEEL_PER_DP = 3f;
    /** A scroll coasts on from this speed, dp/s. */
    private static final float COAST = 150;

    private enum Doing { NOTHING_YET, POINTING, HOLDING, SCROLLING, ZOOMING, DONE }

    private final View view;
    private final Input input;
    private final float density, slop;
    private boolean touchscreen;
    private float speed = 1f, scale = 1f;
    /** Where the picture is in the view. */
    private final RectF picture = new RectF();

    private Doing doing = Doing.DONE;
    /** Whether this can still be a tap or a hold. */
    private boolean tappable;
    /** Where each finger last was, by pointer id. */
    private final float[] lastX = new float[32], lastY = new float[32];
    /** How far the fingers went together, and how far apart they were, since the last one landed. */
    private float wentX, wentY, startSpan;
    private int most;
    private long lastMove;
    private float fracX, fracY, wheelV, wheelH;
    /** The button held down: 1 left, 2 right, 0 none. */
    private int pressed;

    // Touchscreen.
    /** Where the pointer was put, in the view. */
    private float atX, atY;
    /** The fingers this began with, a bit per pointer id: any that land once it's under way don't count. */
    private int fingers;
    /** The button is down but the fingers haven't moved: their wobble isn't a drag. */
    private boolean resting;
    private long tapTime;

    private final Runnable hold = this::held;
    private final OverScroller coast;
    private int coastX, coastY;
    private final VelocityTracker velocity = VelocityTracker.obtain();

    Fingers(View view, Input input) {
        this.view = view;
        this.input = input;
        density = view.getResources().getDisplayMetrics().density;
        slop = 8 * density;
        coast = new OverScroller(view.getContext());
    }

    void setTouchscreen(boolean on) {
        if (on == touchscreen) return;
        cancel();
        touchscreen = on;
    }

    void setSpeed(float s) {
        speed = s;
    }

    /** Where the picture is in the view, and the stream's pixels per view pixel. */
    void setPicture(float left, float top, float width, float height, float scale) {
        picture.set(left, top, left + width, top + height);
        this.scale = scale;
    }

    void onTouch(MotionEvent e) {
        int at = e.getActionIndex();
        if (e.getActionMasked() == MotionEvent.ACTION_DOWN) velocity.clear();
        velocity.addMovement(e);
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                // Movement comes as the screen reads it, not once per refresh.
                view.requestUnbufferedDispatch(e);
                // A touch that catches a coasting scroll only stops it.
                tappable = coast.isFinished() || coast.getCurrVelocity() < COAST * density;
                coast.forceFinished(true);
                doing = Doing.NOTHING_YET;
                most = 0;
                lastMove = e.getEventTime();
                landed(e, at);
                break;
            case MotionEvent.ACTION_POINTER_DOWN:
                landed(e, at);
                break;
            case MotionEvent.ACTION_MOVE:
                moved(e);
                break;
            case MotionEvent.ACTION_POINTER_UP:
                lifted(e, at);
                break;
            case MotionEvent.ACTION_UP:
                lifted(e, at);
                finish();
                break;
            case MotionEvent.ACTION_CANCEL:
                cancel();
                break;
        }
    }

    private void landed(MotionEvent e, int at) {
        int id = e.getPointerId(at);
        lastX[id] = e.getX(at);
        lastY[id] = e.getY(at);
        if (doing == Doing.POINTING || doing == Doing.SCROLLING) {
            doing = Doing.NOTHING_YET;
            tappable = false;
        }
        if (doing != Doing.NOTHING_YET) return;
        most = Math.max(most, e.getPointerCount());
        fingers = 0;
        for (int i = 0; i < e.getPointerCount(); i++) fingers |= 1 << e.getPointerId(i);
        wentX = wentY = 0;
        startSpan = span(e);
        if (touchscreen) {
            float x = middle(e, false), y = middle(e, true);
            boolean again = most == 1 && e.getEventTime() - tapTime < AGAIN_MS
                    && Math.hypot(x - atX, y - atY) < AGAIN * density;
            if (!again) {
                atX = x;
                atY = y;
            }
            place();
        }
        view.removeCallbacks(hold);
        if (tappable) view.postDelayed(hold, HOLD_MS);
    }

    private void moved(MotionEvent e) {
        int n = e.getPointerCount();
        float allX = 0, allY = 0, mostX = 0, mostY = 0;
        for (int i = 0; i < n; i++) {
            int id = e.getPointerId(i);
            float dx = e.getX(i) - lastX[id], dy = e.getY(i) - lastY[id];
            lastX[id] = e.getX(i);
            lastY[id] = e.getY(i);
            allX += dx / n;
            allY += dy / n;
            if (Math.hypot(dx, dy) > Math.hypot(mostX, mostY)) {
                mostX = dx;
                mostY = dy;
            }
        }
        wentX += allX;
        wentY += allY;
        if (doing == Doing.NOTHING_YET) decide(e, n);
        if (doing == Doing.POINTING || doing == Doing.HOLDING) {
            if (touchscreen) follow(e);
            // The finger that moves is the one that points: others may rest,
            // or take over when it runs out of room.
            else point(mostX, mostY, e.getEventTime());
        } else if (doing == Doing.SCROLLING) {
            lastMove = e.getEventTime();
            scroll(allX, allY);
        } else if (doing == Doing.ZOOMING) {
            float span = span(e);
            wheel((span - startSpan) / density * WHEEL_PER_DP, 0);
            startSpan = span;
        }
    }

    /** What the movement so far makes this. */
    private void decide(MotionEvent e, int n) {
        double went = Math.hypot(wentX, wentY);
        if (n == 1) {
            if (went <= slop) return;
            doing = Doing.POINTING;
        } else if (n == 2) {
            float spread = Math.abs(span(e) - startSpan);
            if (spread > 1.5 * went) {
                if (spread <= 2 * slop) return;
                doing = Doing.ZOOMING;
                input.zooming(true);
            } else {
                if (went <= slop) return;
                doing = Doing.SCROLLING;
            }
        } else {
            if (went > slop) view.removeCallbacks(hold);
            if (went <= 4 * slop) return;
            // The same as the Mac app's swipes.
            if (Math.abs(wentX) > Math.abs(wentY)) input.chord(0x1D, 0xE05B, wentX < 0 ? 0xE04D : 0xE04B);
            else input.chord(0xE05B, wentY < 0 ? 0x0F : 0x20);
            doing = Doing.DONE;
        }
        view.removeCallbacks(hold);
    }

    private void held() {
        if (doing != Doing.NOTHING_YET || !onPicture()) return;
        if (most > 2) {
            doing = Doing.DONE;
            return;
        }
        doing = Doing.HOLDING;
        resting = true;
        wentX = wentY = 0;
        if (touchscreen) place();
        pressed = most;
        input.button(pressed, true);
        view.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS);
    }

    private void lifted(MotionEvent e, int at) {
        if (doing == Doing.NOTHING_YET) {
            view.removeCallbacks(hold);
            if (tappable && onPicture()) {
                if (touchscreen) place();
                // Buttons: 1 left, 2 right, 3 middle.
                input.click(Math.min(most, 3));
                if (most == 1) tapTime = e.getEventTime();
            }
            doing = Doing.DONE;
        } else if (doing == Doing.SCROLLING) {
            // Fingers that stopped before lifting leave the page where it is.
            if (e.getEventTime() - lastMove < STOPPED_MS) coast(e.getPointerId(at));
            doing = Doing.DONE;
        } else if (doing == Doing.HOLDING && touchscreen) {
            // Without one of its fingers, there's no spot left to follow.
            if ((fingers & 1 << e.getPointerId(at)) != 0) finish();
        }
    }

    /** Nothing stays pressed. */
    private void finish() {
        view.removeCallbacks(hold);
        if (pressed != 0) input.button(pressed, false);
        pressed = 0;
        if (doing == Doing.ZOOMING) input.zooming(false);
        doing = Doing.DONE;
    }

    /** Drops whatever is going on. */
    void cancel() {
        coast.forceFinished(true);
        finish();
    }

    // ---- the touchscreen's pointer

    /** The pointer goes with the finger pointing, or the ones holding the button. */
    private void follow(MotionEvent e) {
        if (doing == Doing.HOLDING && resting && Math.hypot(wentX, wentY) <= slop / 2) return;
        resting = false;
        atX = middle(e, false);
        atY = middle(e, true);
        place();
    }

    /** Puts the pointer at `atX`, `atY`, or the picture's nearest edge. */
    private void place() {
        if (picture.isEmpty()) return;
        input.moveTo((atX - picture.left) / picture.width(), (atY - picture.top) / picture.height());
    }

    /** A trackpad is all of the view; a touchscreen only the picture, with some room at its edges. */
    private boolean onPicture() {
        float m = MARGIN * density;
        return !touchscreen || atX > picture.left - m && atX < picture.right + m && atY > picture.top - m
                && atY < picture.bottom + m;
    }

    /** Midway between `fingers`, across or down. */
    private float middle(MotionEvent e, boolean down) {
        float sum = 0;
        int n = 0;
        for (int i = 0; i < e.getPointerCount(); i++) {
            if ((fingers & 1 << e.getPointerId(i)) == 0) continue;
            sum += down ? e.getY(i) : e.getX(i);
            n++;
        }
        return sum / Math.max(1, n);
    }

    // ---- the trackpad's

    /** A finger's movement: its own distance at slow speeds, up to ~2.5× when flicked. */
    private void point(float dx, float dy, long t) {
        float ms = Math.max(1, t - lastMove);
        lastMove = t;
        float v = (float) Math.hypot(dx, dy) / density / ms;
        float gain = speed * scale * Math.min(2.5f, 0.8f + 0.6f * v);
        fracX += dx * gain;
        fracY += dy * gain;
        int ix = (int) fracX, iy = (int) fracY;
        fracX -= ix;
        fracY -= iy;
        if (ix != 0 || iy != 0) input.move(ix, iy);
    }

    // ---- the wheel

    /** How far apart the first two fingers are. */
    private static float span(MotionEvent e) {
        return e.getPointerCount() < 2 ? 0 : (float) Math.hypot(e.getX(0) - e.getX(1), e.getY(0) - e.getY(1));
    }

    /** Natural scrolling, like a Mac trackpad: the content follows the fingers. */
    private void scroll(float dx, float dy) {
        wheel(dy / density * WHEEL_PER_DP, -dx / density * WHEEL_PER_DP);
    }

    private void wheel(float v, float h) {
        wheelV += v;
        wheelH += h;
        int iv = (int) wheelV, ih = (int) wheelH;
        wheelV -= iv;
        wheelH -= ih;
        input.wheel(iv, ih);
    }

    /** The scroll goes on at the lifted finger's speed, and slows down. */
    private void coast(int id) {
        velocity.computeCurrentVelocity(1000);
        float vx = velocity.getXVelocity(id), vy = velocity.getYVelocity(id);
        // Mostly one way is that way only, or a page drifts sideways.
        if (Math.abs(vx) < Math.abs(vy) / 2) vx = 0;
        if (Math.abs(vy) < Math.abs(vx) / 2) vy = 0;
        if (Math.hypot(vx, vy) < COAST * density) return;
        coastX = coastY = 0;
        coast.fling(0, 0, (int) vx, (int) vy, Integer.MIN_VALUE, Integer.MAX_VALUE, Integer.MIN_VALUE, Integer.MAX_VALUE);
        view.postOnAnimation(this::coasting);
    }

    private void coasting() {
        if (!coast.computeScrollOffset()) return;
        scroll(coast.getCurrX() - coastX, coast.getCurrY() - coastY);
        coastX = coast.getCurrX();
        coastY = coast.getCurrY();
        view.postOnAnimation(this::coasting);
    }
}
