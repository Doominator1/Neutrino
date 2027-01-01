package dev.neutrino.client;

import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.os.Environment;
import android.os.ParcelFileDescriptor;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;

/**
 * This device's clipboard and the host's, kept in step: text, images and
 * files. Android only shows an app the clipboard while it's in front, so
 * what was copied elsewhere goes over on coming back (`check`). Anything
 * marked as private never leaves the device.
 */
final class ClipboardSync {
    private final Context context;
    private final ClipboardManager manager;
    private final long handle;
    /** What was last sent or received, so it isn't sent (back) again. */
    private String last;
    /** The last images or files from the host, to paste or save. */
    private List<File> received = new ArrayList<>();

    ClipboardSync(Context c, long handle) {
        context = c;
        this.handle = handle;
        manager = c.getSystemService(ClipboardManager.class);
    }

    List<File> received() { return received; }

    void receivedText(String text) {
        last = text;
        received = new ArrayList<>();
        manager.setPrimaryClip(ClipData.newPlainText("Neutrino", text));
    }

    /** `png` is written here, off the UI thread; the rest is `receivedFiles`. */
    static File keep(Context c, byte[] png) throws IOException {
        File dir = new File(ClipboardFiles.folder(c), "image");
        dir.mkdirs();
        File[] old = dir.listFiles();
        if (old != null) for (File f : old) f.delete();
        // A new name each time, or apps show the picture they already know.
        File f = new File(dir, "Image " + System.currentTimeMillis() + ".png");
        try (FileOutputStream out = new FileOutputStream(f)) {
            out.write(png);
        }
        return f;
    }

    void receivedFiles(List<File> files) {
        received = files;
        List<File> all = new ArrayList<>();
        for (File f : files) flatten(f, all);
        if (all.isEmpty()) return;
        List<String> types = new ArrayList<>();
        for (File f : all) if (!types.contains(ClipboardFiles.type(f.getName()))) types.add(ClipboardFiles.type(f.getName()));
        ClipData clip = null;
        for (File f : all) {
            ClipData.Item item = new ClipData.Item(ClipboardFiles.uri(context, f));
            if (clip == null) clip = new ClipData("Neutrino", types.toArray(new String[0]), item);
            else clip.addItem(item);
        }
        last = clip.getItemAt(0).getUri().toString();
        manager.setPrimaryClip(clip);
    }

    /** Apps here paste files, not folders. */
    private static void flatten(File f, List<File> out) {
        File[] inside = f.listFiles();
        if (inside == null) out.add(f);
        else for (File i : inside) flatten(i, out);
    }

    /** Sends what's on the clipboard, if it changed. The window must have the focus. */
    void check() {
        ClipData clip = manager.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0 || confidential(clip.getDescription())) return;
        List<Uri> uris = new ArrayList<>();
        for (int i = 0; i < clip.getItemCount(); i++) {
            Uri u = clip.getItemAt(i).getUri();
            if (u != null && ContentResolver.SCHEME_CONTENT.equals(u.getScheme())) uris.add(u);
        }
        CharSequence text = clip.getItemAt(0).getText();
        if (uris.isEmpty() && (text == null || text.length() == 0)) return;
        String now = uris.isEmpty() ? text.toString().replace("\r\n", "\n") : uris.get(0).toString();
        if (now.equals(last)) return;
        last = now;
        if (uris.isEmpty()) Native.setClipboard(handle, now);
        else if (!ClipboardFiles.AUTHORITY.equals(uris.get(0).getAuthority())) send(uris);
    }

    private static boolean confidential(ClipDescription d) {
        return d.getExtras() != null && d.getExtras().getBoolean("android.content.extra.IS_SENSITIVE");
    }

    /** Opened right here, while Android lets us; read later. */
    private void send(List<Uri> uris) {
        ContentResolver from = context.getContentResolver();
        String type = from.getType(uris.get(0));
        try {
            if (uris.size() == 1 && type != null && type.startsWith("image/")) {
                InputStream in = from.openInputStream(uris.get(0));
                new Thread(() -> sendImage(in), "clipboard-image").start();
                return;
            }
            String[] names = new String[uris.size()];
            ParcelFileDescriptor[] files = new ParcelFileDescriptor[names.length];
            for (int i = 0; i < names.length; i++) {
                names[i] = name(from, uris.get(i));
                files[i] = from.openFileDescriptor(uris.get(i), "r");
                if (files[i] == null) return;
            }
            int[] fds = new int[files.length];
            for (int i = 0; i < fds.length; i++) fds[i] = files[i].detachFd();
            Native.setClipboardFiles(handle, names, fds);
        } catch (IOException | RuntimeException e) {
            // The app it was copied in doesn't share it (any more).
            android.util.Log.i("Neutrino", "clipboard: " + e);
        }
    }

    private void sendImage(InputStream from) {
        try (InputStream in = from) {
            byte[] image = in.readAllBytes();
            boolean png = image.length > 4 && image[1] == 'P' && image[2] == 'N' && image[3] == 'G';
            if (!png) {
                Bitmap b = BitmapFactory.decodeByteArray(image, 0, image.length);
                if (b == null) return;
                ByteArrayOutputStream out = new ByteArrayOutputStream();
                b.compress(Bitmap.CompressFormat.PNG, 100, out);
                image = out.toByteArray();
            }
            send(image);
        } catch (IOException e) {
            android.util.Log.i("Neutrino", "clipboard: " + e);
        }
    }

    private boolean closed;

    private synchronized void send(byte[] png) {
        if (!closed) Native.setClipboardImage(handle, png);
    }

    /** The connection is about to end: its handle isn't used after this. */
    synchronized void close() { closed = true; }

    private static String name(ContentResolver from, Uri u) {
        try (Cursor c = from.query(u, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c != null && c.moveToFirst() && c.getString(0) != null) return c.getString(0);
        }
        return u.getLastPathSegment() == null ? "file" : u.getLastPathSegment();
    }

    /** Copies `files` into Downloads. Off the UI thread. */
    static void save(Context c, List<File> files) throws IOException {
        for (File f : files) save(c, f, Environment.DIRECTORY_DOWNLOADS);
    }

    private static void save(Context c, File f, String folder) throws IOException {
        File[] inside = f.listFiles();
        if (inside != null) {
            for (File i : inside) save(c, i, folder + "/" + f.getName());
            return;
        }
        ContentValues v = new ContentValues();
        v.put(MediaStore.MediaColumns.DISPLAY_NAME, f.getName());
        v.put(MediaStore.MediaColumns.MIME_TYPE, ClipboardFiles.type(f.getName()));
        v.put(MediaStore.MediaColumns.RELATIVE_PATH, folder);
        Uri to = c.getContentResolver().insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, v);
        if (to == null) throw new IOException("no place in Downloads");
        try (OutputStream out = c.getContentResolver().openOutputStream(to)) {
            Files.copy(f.toPath(), out);
        }
    }
}
