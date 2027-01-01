package dev.neutrino.client;

import android.content.Context;
import android.content.res.ColorStateList;
import android.graphics.Typeface;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.InsetDrawable;
import android.graphics.drawable.LayerDrawable;
import android.graphics.drawable.RippleDrawable;
import android.graphics.drawable.StateListDrawable;
import android.text.SpannableString;
import android.text.Spanned;
import android.text.style.ForegroundColorSpan;
import android.text.style.RelativeSizeSpan;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.AdapterView;
import android.widget.ArrayAdapter;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.ImageButton;
import android.widget.LinearLayout;
import android.widget.RadioButton;
import android.widget.RadioGroup;
import android.widget.SeekBar;
import android.widget.Spinner;
import android.widget.Switch;
import android.widget.TextView;
import java.util.Arrays;
import java.util.List;

/** Material 3 components, made from the platform's own widgets and the drawables in res. */
final class Ui {
    private final Context context;

    Ui(Context c) { context = c; }

    interface IntSink { void accept(int v); }
    interface BoolSink { void accept(boolean v); }
    interface IntLabel { String of(int v); }

    int dp(int v) {
        return Math.round(v * context.getResources().getDisplayMetrics().density);
    }

    GradientDrawable rounded(int color, int radiusDp) {
        GradientDrawable g = new GradientDrawable();
        g.setColor(color);
        g.setCornerRadius(dp(radiusDp));
        return g;
    }

    /** `color` at `percent` opacity. */
    private static int faded(int color, int percent) {
        return (color & 0xFFFFFF) | (255 * percent / 100) << 24;
    }

    private static Typeface medium() {
        return Typeface.create("sans-serif-medium", Typeface.NORMAL);
    }

    /** The touch feedback of a full-width row. */
    Drawable rowRipple() {
        TypedValue v = new TypedValue();
        context.getTheme().resolveAttribute(android.R.attr.selectableItemBackground, v, true);
        return context.getDrawable(v.resourceId);
    }

    TextView text(String s, int sp, int color) {
        TextView t = new TextView(context);
        t.setText(s);
        t.setTextSize(sp);
        t.setTextColor(context.getColor(color));
        return t;
    }

    /** A row's label with smaller text under it. */
    CharSequence twoLines(String label, String under) {
        SpannableString s = new SpannableString(label + "\n" + under);
        int from = label.length() + 1;
        s.setSpan(new RelativeSizeSpan(14 / 16f), from, s.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        s.setSpan(new ForegroundColorSpan(context.getColor(R.color.on_surface_variant)), from, s.length(),
                Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        return s;
    }

    /** Full width inside a card's side margins. */
    LinearLayout.LayoutParams inset(int topDp) {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(-1, -2);
        lp.setMargins(dp(16), dp(topDp), dp(16), 0);
        return lp;
    }

    /** A titled, rounded section; its rows run edge to edge. */
    LinearLayout card(LinearLayout col, String title) {
        TextView t = text(title, 14, R.color.primary);
        t.setTypeface(medium());
        t.setPadding(dp(16), dp(16), dp(16), dp(8));
        col.addView(t);
        LinearLayout c = new LinearLayout(context);
        c.setOrientation(LinearLayout.VERTICAL);
        c.setBackground(rounded(context.getColor(R.color.surface_container), 24));
        c.setClipToOutline(true);
        c.setPadding(0, dp(8), 0, dp(8));
        col.addView(c, new LinearLayout.LayoutParams(-1, -2));
        return c;
    }

    /** A pill button; one under 48dp keeps a 48dp touch target around it. */
    Button button(String label, int heightDp, int sp, int fill, int ink, Runnable onClick) {
        int content = context.getColor(ink), off = context.getColor(R.color.on_surface);
        StateListDrawable pill = new StateListDrawable();
        pill.addState(new int[] {android.R.attr.state_enabled}, rounded(context.getColor(fill), heightDp / 2));
        pill.addState(new int[] {}, rounded(faded(off, 12), heightDp / 2));
        int touch = Math.max(48, heightDp);
        Button b = new Button(context);
        b.setText(label);
        b.setAllCaps(false);
        b.setTextSize(sp);
        b.setLetterSpacing(0);
        b.setTypeface(medium());
        b.setTextColor(new ColorStateList(new int[][] {{android.R.attr.state_enabled}, {}},
                new int[] {content, faded(off, 38)}));
        b.setBackground(new InsetDrawable(new RippleDrawable(ColorStateList.valueOf(faded(content, 20)), pill, null),
                0, dp((touch - heightDp) / 2), 0, dp((touch - heightDp) / 2)));
        b.setStateListAnimator(null);
        b.setMinHeight(dp(touch));
        b.setMinimumHeight(dp(touch));
        b.setPadding(dp(24), 0, dp(24), 0);
        b.setOnClickListener(v -> onClick.run());
        return b;
    }

    ImageButton icon(int drawable, String label, Runnable onClick) {
        ImageButton b = new ImageButton(context);
        b.setImageResource(drawable);
        b.setContentDescription(label);
        TypedValue v = new TypedValue();
        context.getTheme().resolveAttribute(android.R.attr.selectableItemBackgroundBorderless, v, true);
        b.setBackgroundResource(v.resourceId);
        b.setOnClickListener(x -> onClick.run());
        return b;
    }

    /** A row showing a setting and its value, opening a menu of the choices. */
    Spinner menu(String label, List<String> items, int selected, IntSink onPick) {
        Spinner s = new Spinner(context, Spinner.MODE_DROPDOWN);
        ArrayAdapter<String> a = new ArrayAdapter<String>(context, android.R.layout.simple_spinner_item, items) {
            @Override public View getView(int pos, View v, ViewGroup p) {
                TextView t = (TextView) super.getView(pos, v, p);
                t.setSingleLine(false);
                t.setTextSize(16);
                t.setTextColor(context.getColor(R.color.on_surface));
                t.setText(twoLines(label, getItem(pos)));
                t.setCompoundDrawablesWithIntrinsicBounds(0, 0, R.drawable.arrow_drop_down, 0);
                t.setPadding(dp(16), dp(10), dp(16), dp(10));
                return t;
            }
            @Override public View getDropDownView(int pos, View v, ViewGroup p) {
                TextView t = (TextView) super.getDropDownView(pos, v, p);
                boolean on = pos == s.getSelectedItemPosition();
                t.setTextSize(16);
                t.setTextColor(context.getColor(on ? R.color.on_secondary_container : R.color.on_surface));
                t.setBackgroundColor(on ? context.getColor(R.color.secondary_container) : 0);
                t.setPadding(dp(16), dp(12), dp(16), dp(12));
                return t;
            }
        };
        a.setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item);
        s.setAdapter(a);
        s.setBackground(rowRipple());
        GradientDrawable popup = rounded(context.getColor(R.color.surface_container_highest), 8);
        popup.setPadding(0, dp(8), 0, dp(8));
        s.setPopupBackgroundDrawable(popup);
        s.setPadding(0, 0, 0, 0);
        s.setSelection(Math.max(0, selected), false);
        s.setOnItemSelectedListener(new AdapterView.OnItemSelectedListener() {
            @Override public void onItemSelected(AdapterView<?> p, View v, int pos, long id) { onPick.accept(pos); }
            @Override public void onNothingSelected(AdapterView<?> p) {}
        });
        return s;
    }

    Switch toggle(CharSequence label, boolean on, BoolSink onChange) {
        Switch s = new Switch(context);
        s.setText(label);
        s.setTextSize(16);
        s.setTextColor(context.getColor(R.color.on_surface));
        s.setThumbDrawable(context.getDrawable(R.drawable.switch_thumb));
        s.setTrackDrawable(context.getDrawable(R.drawable.switch_track));
        s.setSwitchMinWidth(dp(52));
        s.setSwitchPadding(dp(16));
        s.setBackground(rowRipple());
        s.setMinHeight(dp(56));
        s.setPadding(dp(16), dp(10), dp(16), dp(10));
        s.setChecked(on);
        s.setOnCheckedChangeListener((v, checked) -> onChange.accept(checked));
        return s;
    }

    /** A label with the live value across from it, over a slider. */
    void slider(LinearLayout parent, String label, int max, int value, IntLabel describe, IntSink onChange) {
        LinearLayout head = new LinearLayout(context);
        head.setPadding(dp(16), dp(12), dp(16), 0);
        head.addView(text(label, 16, R.color.on_surface), new LinearLayout.LayoutParams(0, -2, 1));
        TextView shown = text(describe.of(value), 14, R.color.on_surface_variant);
        head.addView(shown);
        parent.addView(head);
        parent.addView(track(label, max, value, describe, v -> {
            shown.setText(describe.of(v));
            onChange.accept(v);
        }), new LinearLayout.LayoutParams(-1, -2));
    }

    SeekBar track(String label, int max, int value, IntLabel describe, IntSink onChange) {
        SeekBar s = new SeekBar(context);
        s.setMax(max);
        s.setProgress(value);
        s.setProgressDrawable(context.getDrawable(R.drawable.slider_track));
        s.setProgressTintList(null);
        s.setProgressBackgroundTintList(null);
        s.setMinHeight(dp(16));
        s.setMaxHeight(dp(16));
        s.setThumb(context.getDrawable(R.drawable.slider_handle));
        s.setThumbTintList(null);
        s.setSplitTrack(false);
        s.setBackground(null);
        s.setPadding(dp(16), dp(4), dp(16), dp(4));
        s.setContentDescription(label);
        s.setStateDescription(describe.of(value));
        s.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override public void onProgressChanged(SeekBar b, int p, boolean user) {
                b.setStateDescription(describe.of(p));
                if (user) onChange.accept(p);
            }
            @Override public void onStartTrackingTouch(SeekBar b) {}
            @Override public void onStopTrackingTouch(SeekBar b) {}
        });
        return s;
    }

    /** A slider that stops at a few buffer sizes, each written under its mark. */
    void stops(LinearLayout parent, String label, String about, int[] stops, String automatic, int value,
            IntSink onChange) {
        TextView title = text("", 16, R.color.on_surface);
        title.setText(twoLines(label, about));
        title.setPadding(dp(16), dp(12), dp(16), 0);
        parent.addView(title);

        int last = stops.length - 1, at = Arrays.binarySearch(stops, value);
        TextView[] names = new TextView[stops.length];
        FrameLayout under = new FrameLayout(context);
        for (int i = 0; i <= last; i++) {
            names[i] = text(stops[i] == 0 ? automatic : i == last ? stops[i] + " ms" : "" + stops[i], 12, R.color.on_surface_variant);
            names[i].setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
            under.addView(names[i], new FrameLayout.LayoutParams(-2, -2));
        }
        IntSink mark = on -> {
            for (int i = 0; i <= last; i++) {
                names[i].setTextColor(context.getColor(i == on ? R.color.primary : R.color.on_surface_variant));
                names[i].setTypeface(i == on ? medium() : Typeface.DEFAULT);
            }
        };
        mark.accept(at);
        // Centred under the marks, the outer two flush with the slider's ends.
        under.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
            for (int i = 0; i <= last; i++) {
                float room = r - l - names[i].getWidth(), centred = (r - l) * i / (float) last - names[i].getWidth() / 2f;
                names[i].setTranslationX(Math.max(0, Math.min(room, centred)));
            }
        });

        SeekBar s = track(label, last, at, i -> stops[i] == 0 ? automatic : stops[i] + " ms", i -> {
            mark.accept(i);
            onChange.accept(stops[i]);
        });
        s.setTickMark(context.getDrawable(R.drawable.slider_stop));
        // The track goes on a little past the last mark.
        LayerDrawable track = (LayerDrawable) s.getProgressDrawable().mutate();
        for (int i = 0; i < track.getNumberOfLayers(); i++) track.setLayerInset(i, -dp(6), 0, -dp(6), 0);
        parent.addView(s, new LinearLayout.LayoutParams(-1, -2));
        LinearLayout.LayoutParams lp = inset(0);
        lp.bottomMargin = dp(8);
        parent.addView(under, lp);
    }

    /** A few choices side by side in one pill, the one that's on a pill inside it. */
    RadioGroup choice(String[] names, int selected, IntSink onPick) {
        RadioGroup group = new RadioGroup(context);
        group.setOrientation(LinearLayout.HORIZONTAL);
        group.setBackground(new InsetDrawable(rounded(context.getColor(R.color.surface_container_highest), 20), 0, dp(4), 0, dp(4)));
        group.setPadding(0, 0, 0, 0);
        int on = context.getColor(R.color.on_primary), off = context.getColor(R.color.on_surface_variant);
        for (int i = 0; i < names.length; i++) {
            StateListDrawable shape = new StateListDrawable();
            shape.addState(new int[] {android.R.attr.state_checked}, rounded(context.getColor(R.color.primary), 20));
            RadioButton r = new RadioButton(context);
            r.setId(View.generateViewId());
            r.setText(names[i]);
            r.setTextSize(14);
            r.setTypeface(medium());
            r.setGravity(Gravity.CENTER);
            r.setButtonDrawable(null);
            r.setTextColor(new ColorStateList(new int[][] {{android.R.attr.state_checked}, {}}, new int[] {on, off}));
            r.setBackground(new InsetDrawable(new RippleDrawable(ColorStateList.valueOf(faded(off, 20)), shape, rounded(0xFFFFFFFF, 20)),
                    0, dp(4), 0, dp(4)));
            r.setPadding(0, 0, 0, 0);
            group.addView(r, new RadioGroup.LayoutParams(0, dp(48), 1));
            if (i == selected) group.check(r.getId());
            int index = i;
            r.setOnCheckedChangeListener((v, checked) -> {
                if (checked) onPick.accept(index);
            });
        }
        return group;
    }
}
