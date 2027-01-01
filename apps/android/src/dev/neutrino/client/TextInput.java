package dev.neutrino.client;

import android.text.Editable;
import android.text.Selection;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.InputMethodManager;
import java.text.Normalizer;

/**
 * What the phone's keyboard types into. It edits text here as in any text
 * field (swiped words, suggestions, autocorrect, moving the cursor), and
 * after each edit the host gets the keys that make its text the same:
 * arrows, backspaces and what's new.
 *
 * The host's cursor can only be followed while this is what moves it. After
 * a click, a PC key or a new line, it starts again from nothing.
 */
final class TextInput extends BaseInputConnection {
    private static final int LEFT = 0xE04B, RIGHT = 0xE04D, BACKSPACE = 0x0E, DELETE = 0xE053, ENTER = 0x1C;

    private final View view;
    private final Input input;
    private final InputMethodManager imm;
    /** What the host has, and where its cursor is in it. */
    private String sent = "";
    private int caret;
    private int batch;

    TextInput(View view, Input input) {
        super(view, true);
        this.view = view;
        this.input = input;
        imm = view.getContext().getSystemService(InputMethodManager.class);
    }

    void reset() {
        if (sent.isEmpty() && getEditable().length() == 0) return;
        getEditable().clear();
        sent = "";
        caret = 0;
        imm.restartInput(view);
    }

    private void sync() {
        if (batch > 0) return;
        Editable text = getEditable();
        int cursor = Math.max(0, Selection.getSelectionEnd(text));
        String before = typeable(text.subSequence(0, cursor));
        String want = before + typeable(text.subSequence(cursor, text.length()));
        int shorter = Math.min(want.length(), sent.length()), start = 0, end = 0;
        while (start < shorter && want.charAt(start) == sent.charAt(start)) start++;
        while (end < shorter - start
                && want.charAt(want.length() - 1 - end) == sent.charAt(sent.length() - 1 - end)) end++;
        if (!want.equals(sent)) {
            moveTo(sent.length() - end);
            for (int i = sent.length() - end; i > start; i--) input.tap(BACKSPACE);
            input.type(want.substring(start, want.length() - end));
            sent = want;
            caret = want.length() - end;
        }
        moveTo(before.length());
        if (input.shortcut() || want.indexOf('\n') >= 0) {
            reset();
        } else {
            imm.updateSelection(view, Selection.getSelectionStart(text), cursor,
                    getComposingSpanStart(text), getComposingSpanEnd(text));
        }
    }

    private void moveTo(int to) {
        for (; caret > to; caret--) input.tap(LEFT);
        for (; caret < to; caret++) input.tap(RIGHT);
    }

    /** The text in characters a US keyboard has: accents dropped, curly quotes straight, emoji left out. */
    private static String typeable(CharSequence text) {
        String s = Normalizer.normalize(text, Normalizer.Form.NFKD)
                .replace('‘', '\'').replace('’', '\'').replace('“', '"').replace('”', '"')
                .replace('–', '-').replace('—', '-');
        return s.replaceAll("[^\\n\\t -~]", "");
    }

    // ---- edits from the keyboard

    @Override
    public boolean beginBatchEdit() {
        batch++;
        return true;
    }

    @Override
    public boolean endBatchEdit() {
        if (batch > 0 && --batch == 0) sync();
        return batch > 0;
    }

    @Override
    public boolean setSelection(int start, int end) {
        boolean ok = super.setSelection(start, end);
        sync();
        return ok;
    }

    /** Past what was typed here, there's still the host's own text to delete. */
    @Override
    public boolean deleteSurroundingText(int before, int after) {
        Editable text = getEditable();
        int hostBefore = before - Math.max(0, Selection.getSelectionStart(text));
        int hostAfter = after - (text.length() - Math.max(0, Selection.getSelectionEnd(text)));
        beginBatchEdit();
        super.deleteSurroundingText(before, after);
        endBatchEdit();
        for (int i = 0; i < hostBefore; i++) input.tap(BACKSPACE);
        for (int i = 0; i < hostAfter; i++) input.tap(DELETE);
        return true;
    }

    @Override
    public boolean performEditorAction(int action) {
        input.tap(ENTER);
        reset();
        return true;
    }

    @Override
    public boolean sendKeyEvent(KeyEvent e) {
        boolean down = e.getAction() == KeyEvent.ACTION_DOWN;
        if (e.getKeyCode() == KeyEvent.KEYCODE_DEL) {
            if (down) backspace();
            return true;
        }
        int c = e.getUnicodeChar();
        if (c >= ' ' && c <= '~' && !e.isCtrlPressed() && !e.isAltPressed() && !e.isMetaPressed()) {
            if (down) commitText(String.valueOf((char) c), 1);
            return true;
        }
        boolean taken = input.key(e);
        if (taken) reset();
        return taken;
    }

    private void backspace() {
        Editable text = getEditable();
        int from = Selection.getSelectionStart(text), to = Selection.getSelectionEnd(text);
        if (from >= 0 && from != to) commitText("", 1);
        else deleteSurroundingText(to > 0 ? to - Character.offsetByCodePoints(text, to, -1) : 1, 0);
    }

    @Override
    public ExtractedText getExtractedText(ExtractedTextRequest request, int flags) {
        ExtractedText t = new ExtractedText();
        t.text = getEditable().toString();
        t.partialStartOffset = t.partialEndOffset = -1;
        t.selectionStart = Math.max(0, Selection.getSelectionStart(getEditable()));
        t.selectionEnd = Math.max(0, Selection.getSelectionEnd(getEditable()));
        return t;
    }
}
