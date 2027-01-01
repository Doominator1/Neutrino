package dev.neutrino.client;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Insets;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.os.Bundle;
import android.text.Editable;
import android.text.InputType;
import android.text.TextUtils;
import android.text.TextWatcher;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.ArrayAdapter;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ImageButton;
import android.widget.LinearLayout;
import android.widget.ListPopupWindow;
import android.widget.ScrollView;
import android.widget.TextView;
import java.util.List;

/**
 * Connect and the settings: the Android counterpart of the Mac app's menu
 * bar panel. During a session the same settings are in `SessionMenu`.
 */
public final class MainActivity extends Activity {
    /** How the last session ended, shown under the title. */
    static String lastMessage = "";
    static boolean lastWasError;
    /** It ended for want of the right password. */
    static boolean locked;

    private Settings settings;
    private Passwords passwords;
    private TextView status, hostError, passwordError;
    private Button connect, update;
    private EditText hostField, passwordField;
    /** Asking a host about its password. Each ask has its number, so a late answer to an old one is ignored. */
    private boolean checking;
    private int check;
    private ImageButton savedHosts;
    private Ui ui;
    private SettingsPanel panel;
    private LinearLayout cards;

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        settings = new Settings(this);
        passwords = new Passwords(this);
        ui = new Ui(this);

        LinearLayout col = new LinearLayout(this);
        col.setOrientation(LinearLayout.VERTICAL);
        col.setPadding(ui.dp(16), ui.dp(24), ui.dp(16), ui.dp(24));

        TextView title = ui.text("Neutrino", 32, R.color.on_surface);
        title.setPadding(ui.dp(16), 0, ui.dp(16), 0);
        col.addView(title);
        status = ui.text("", 14, R.color.on_surface_variant);
        status.setPadding(ui.dp(16), ui.dp(4), ui.dp(16), ui.dp(8));
        col.addView(status);

        update = ui.button("", 56, 16, R.color.secondary_container, R.color.on_secondary_container, () -> Updates.install(this));
        col.addView(update, ui.inset(8));

        LinearLayout conn = ui.card(col, "Connection");
        hostField = field("Address", InputType.TYPE_TEXT_VARIATION_URI);
        hostField.setText(settings.host());
        onEdit(hostField, () -> {
            showError(hostField, hostError, "");
            lock(false);
            stopChecking();
        });
        // The saved hosts drop down from the field's own end.
        savedHosts = ui.icon(R.drawable.arrow_drop_down, "Saved hosts", this::showSavedHosts);
        FrameLayout hostRow = new FrameLayout(this);
        hostRow.addView(hostField, new FrameLayout.LayoutParams(-1, -2));
        hostRow.addView(savedHosts, new FrameLayout.LayoutParams(ui.dp(48), ui.dp(48), Gravity.END | Gravity.CENTER_VERTICAL));
        conn.addView(hostRow, ui.inset(8));
        hostError = error(conn);
        passwordField = field("Password", InputType.TYPE_TEXT_VARIATION_PASSWORD);
        onEdit(passwordField, () -> showError(passwordField, passwordError, ""));
        conn.addView(passwordField, ui.inset(8));
        passwordError = error(conn);
        lock(false);
        connect = ui.button("Connect", 56, 16, R.color.primary, R.color.on_primary, this::connectTapped);
        conn.addView(connect, ui.inset(16));
        conn.setPadding(0, ui.dp(8), 0, ui.dp(16));

        cards = new LinearLayout(this);
        cards.setOrientation(LinearLayout.VERTICAL);
        col.addView(cards);

        ScrollView scroll = new ScrollView(this);
        scroll.addView(col);
        // Edge to edge: keep clear of the bars and the keyboard.
        scroll.setOnApplyWindowInsetsListener((v, insets) -> {
            Insets i = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.ime()
                    | WindowInsets.Type.displayCutout());
            v.setPadding(i.left, i.top, i.right, i.bottom);
            return WindowInsets.CONSUMED;
        });
        setContentView(scroll);
    }

    @Override
    protected void onResume() {
        super.onResume();
        // Every setting can have changed during a session.
        cards.removeAllViews();
        panel = new SettingsPanel(this, settings);
        panel.addTo(cards);
        if (locked) {
            locked = false;
            askPassword(lastWasError ? lastMessage : "");
            lastMessage = "";
            lastWasError = false;
        }
        refresh();
        Updates.screen = this;
        Updates.check(this);
    }

    @Override
    protected void onPause() {
        super.onPause();
        Updates.screen = null;
    }

    private EditText field(String hint, int kind) {
        EditText f = new EditText(this);
        f.setHint(hint);
        f.setHintTextColor(getColor(R.color.on_surface_variant));
        f.setTextColor(getColor(R.color.on_surface));
        f.setTextSize(16);
        f.setSingleLine(true);
        f.setInputType(InputType.TYPE_CLASS_TEXT | kind);
        // Android sets passwords in monospace.
        f.setTypeface(Typeface.DEFAULT);
        f.setImeOptions(EditorInfo.IME_ACTION_GO);
        f.setBackgroundResource(R.drawable.text_field);
        f.setPadding(ui.dp(16), 0, ui.dp(16), 0);
        f.setMinHeight(ui.dp(56));
        f.setOnEditorActionListener((v, id, e) -> {
            if (!checking) connect();
            return true;
        });
        return f;
    }

    private static void onEdit(EditText f, Runnable edited) {
        f.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
            @Override public void onTextChanged(CharSequence s, int start, int before, int count) {}
            @Override public void afterTextChanged(Editable s) { edited.run(); }
        });
    }

    /** What's wrong with the field above, once something is. */
    private TextView error(LinearLayout card) {
        TextView t = ui.text("", 12, R.color.error);
        t.setPadding(ui.dp(32), ui.dp(4), ui.dp(32), 0);
        t.setVisibility(View.GONE);
        card.addView(t);
        return t;
    }

    void refresh() {
        status.setText(lastMessage.isEmpty() ? "Not connected" : lastMessage);
        status.setTextColor(getColor(lastWasError ? R.color.error : R.color.on_surface_variant));
        if (!Updates.problem.isEmpty()) {
            status.setText(Updates.problem);
            status.setTextColor(getColor(R.color.error));
        }
        update.setVisibility(Updates.newer == null ? View.GONE : View.VISIBLE);
        update.setEnabled(!Updates.installing);
        update.setText(Updates.installing ? "Updating…" : "Update to " + Updates.newer);
        boolean saved = !settings.savedHosts().isEmpty();
        savedHosts.setVisibility(saved ? View.VISIBLE : View.GONE);
        hostField.setPadding(ui.dp(16), 0, ui.dp(saved ? 52 : 16), 0);
    }

    /** The saved hosts under the field: a tap fills one in, its ✕ forgets it. */
    private void showSavedHosts() {
        List<String> hosts = settings.savedHosts();
        String current = hostField.getText().toString().trim();
        ListPopupWindow list = new ListPopupWindow(this);
        list.setAdapter(new ArrayAdapter<String>(this, 0, hosts) {
            @Override public View getView(int pos, View v, ViewGroup p) {
                String host = getItem(pos);
                boolean on = host.equals(current);
                TextView name = ui.text(host, 16, on ? R.color.on_secondary_container : R.color.on_surface);
                name.setSingleLine(true);
                name.setEllipsize(TextUtils.TruncateAt.MIDDLE);
                LinearLayout row = new LinearLayout(MainActivity.this);
                row.setGravity(Gravity.CENTER_VERTICAL);
                row.setPadding(ui.dp(16), 0, 0, 0);
                row.setMinimumHeight(ui.dp(48));
                if (on) row.setBackgroundColor(getColor(R.color.secondary_container));
                row.addView(name, new LinearLayout.LayoutParams(0, -2, 1));
                // Not focusable, or the row itself couldn't be tapped.
                ImageButton remove = ui.icon(R.drawable.close, "Remove " + host, () -> {
                    settings.removeHost(host);
                    HostAddress address = HostAddress.parse(host);
                    if (address != null) passwords.remove(address);
                    remove(host);
                    if (isEmpty()) list.dismiss();
                    refresh();
                });
                remove.setFocusable(false);
                row.addView(remove, new LinearLayout.LayoutParams(ui.dp(48), ui.dp(48)));
                return row;
            }
        });
        GradientDrawable popup = ui.rounded(getColor(R.color.surface_container_highest), 8);
        popup.setPadding(0, ui.dp(8), 0, ui.dp(8));
        list.setBackgroundDrawable(popup);
        list.setAnchorView(hostField);
        list.setVerticalOffset(ui.dp(4));
        list.setModal(true);
        list.setOnItemClickListener((p, v, pos, id) -> {
            hostField.setText(hosts.get(pos));
            hostField.setSelection(hostField.length());
            list.dismiss();
        });
        list.show();
        list.getListView().setDivider(null);
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        panel.onPermission(permissions);
    }

    private static void showError(EditText field, TextView error, String message) {
        error.setText(message);
        error.setVisibility(message.isEmpty() ? View.GONE : View.VISIBLE);
        field.setActivated(!message.isEmpty());
    }

    /** Shows the password field while the host entered needs one typed. */
    private void lock(boolean on) {
        passwordField.setVisibility(on ? View.VISIBLE : View.GONE);
        if (on) return;
        passwordField.setText("");
        showError(passwordField, passwordError, "");
    }

    private void askPassword(String error) {
        lock(true);
        showError(passwordField, passwordError, error);
        passwordField.requestFocus();
        passwordField.selectAll();
        passwordField.post(() -> getSystemService(InputMethodManager.class).showSoftInput(passwordField, 0));
    }

    private void stopChecking() {
        check++;
        checking = false;
        if (connect != null) connect.setText("Connect");
    }

    private void connectTapped() {
        if (checking) stopChecking(); else connect();
    }

    /** With a saved password the session starts at once. Otherwise the host is asked first whether it takes
     *  what was typed, or needs a password. */
    private void connect() {
        String name = hostField.getText().toString().trim();
        settings.setHost(name);
        HostAddress host = HostAddress.parse(name);
        if (host == null) {
            showError(hostField, hostError, name.isEmpty() ? "Enter the host's address" : "Enter an address, or address:port");
            return;
        }
        String entered = passwordField.getText().toString();
        String typed = entered.isEmpty() ? null : entered;
        if (typed == null && passwords.get(host) != null) {
            start(name);
            return;
        }
        stopChecking();
        int ask = check;
        checking = true;
        connect.setText("Cancel");
        new Thread(() -> {
            String refused = Native.check(host.host, host.port, typed);
            runOnUiThread(() -> {
                if (ask != check || isDestroyed()) return;
                stopChecking();
                if (refused == null) {
                    if (typed != null) passwords.save(host, typed);
                    start(name);
                    return;
                }
                int space = refused.indexOf(' ');
                int kind = Integer.parseInt(refused.substring(0, space));
                String why = refused.substring(space + 1);
                if (kind == Native.PASSWORD_NEEDED) askPassword("");
                else if (kind == Native.PASSWORD_WRONG) askPassword(why);
                else showError(hostField, hostError, why);
            });
        }, "check").start();
    }

    private void start(String name) {
        settings.saveHost(name);
        lastMessage = "";
        lastWasError = false;
        lock(false);
        startActivity(new Intent(this, StreamActivity.class).putExtra(StreamActivity.EXTRA_HOST, name));
    }

    @Override
    protected void onStop() {
        super.onStop();
        stopChecking();
    }
}
