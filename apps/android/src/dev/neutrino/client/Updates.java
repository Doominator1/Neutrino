package dev.neutrino.client;

import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;

/**
 * Newer versions on GitHub: looked for once a day, installed on a tap.
 * Android asks before it installs one, and only takes it if it's signed like
 * this app. It tells this receiver how that goes.
 */
public final class Updates extends BroadcastReceiver {
    private static final String RELEASES = "https://github.com/Doominator1/Neutrino/releases/";
    private static final long DAY = 24 * 60 * 60 * 1000;

    /** The newest version, if it's newer than this one. */
    static String newer;
    static boolean installing;
    /** Why the last one couldn't be installed. */
    static String problem = "";
    /** While it's in front. */
    static MainActivity screen;
    private static long checked = -DAY;

    private static void onMain(Runnable r) { new Handler(Looper.getMainLooper()).post(r); }

    private static void changed() {
        if (screen != null) screen.refresh();
    }

    static void check(Context c) {
        if (SystemClock.elapsedRealtime() - checked < DAY) return;
        Context app = c.getApplicationContext();
        new Thread(() -> {
            try {
                HttpURLConnection http = (HttpURLConnection) new URL(RELEASES + "latest").openConnection();
                http.setRequestMethod("HEAD");
                http.setInstanceFollowRedirects(false);
                http.getResponseCode();
                // To `tag/v1.2.3`.
                String to = http.getHeaderField("Location");
                http.disconnect();
                String version = to == null ? "" : to.substring(to.lastIndexOf('/') + 1);
                String current = app.getPackageManager().getPackageInfo(app.getPackageName(), 0).versionName;
                onMain(() -> {
                    checked = SystemClock.elapsedRealtime();
                    newer = version.startsWith("v") && isNewer(version.substring(1), current) ? version.substring(1) : null;
                    changed();
                });
            } catch (IOException | PackageManager.NameNotFoundException e) {
                // Next time.
            }
        }, "update check").start();
    }

    static void install(Context c) {
        if (newer == null || installing) return;
        installing = true;
        problem = "";
        changed();
        Context app = c.getApplicationContext();
        String url = RELEASES + "download/v" + newer + "/Neutrino.apk";
        new Thread(() -> {
            try {
                download(app, url);
            } catch (IOException e) {
                onMain(() -> done("Couldn't update. The download failed."));
            }
        }, "update").start();
    }

    private static void download(Context c, String url) throws IOException {
        PackageInstaller installer = c.getPackageManager().getPackageInstaller();
        PackageInstaller.SessionParams params = new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setAppPackageName(c.getPackageName());
        int id = installer.createSession(params);
        try (PackageInstaller.Session session = installer.openSession(id)) {
            try (InputStream in = new URL(url).openStream(); OutputStream out = session.openWrite("Neutrino.apk", 0, -1)) {
                byte[] buffer = new byte[1 << 16];
                for (int n; (n = in.read(buffer)) > 0; ) out.write(buffer, 0, n);
                session.fsync(out);
            } catch (IOException e) {
                session.abandon();
                throw e;
            }
            // Android fills in how it went.
            int flags = PendingIntent.FLAG_UPDATE_CURRENT | (Build.VERSION.SDK_INT >= 31 ? PendingIntent.FLAG_MUTABLE : 0);
            session.commit(PendingIntent.getBroadcast(c, 0, new Intent(c, Updates.class), flags).getIntentSender());
        }
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onReceive(Context c, Intent i) {
        switch (i.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            case PackageInstaller.STATUS_PENDING_USER_ACTION:
                Intent ask = i.getParcelableExtra(Intent.EXTRA_INTENT);
                // It may never be answered, so the button comes back.
                done("");
                if (ask != null && screen != null) screen.startActivity(ask);
                break;
            case PackageInstaller.STATUS_SUCCESS:
            case PackageInstaller.STATUS_FAILURE_ABORTED:
                done("");
                break;
            default:
                done("Couldn't update. " + i.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE));
        }
    }

    private static void done(String why) {
        installing = false;
        problem = why;
        changed();
    }

    private static boolean isNewer(String a, String b) {
        try {
            String[] x = a.split("\\."), y = b.split("\\.");
            for (int i = 0; i < Math.min(x.length, y.length); i++) {
                int d = Integer.parseInt(x[i]) - Integer.parseInt(y[i]);
                if (d != 0) return d > 0;
            }
            return x.length > y.length;
        } catch (NumberFormatException e) {
            return false;
        }
    }
}
