package dev.neutrino.client;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import android.webkit.MimeTypeMap;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.Locale;

/**
 * The images and files from the host's clipboard, for the app they're pasted
 * in: Android lets it read exactly the ones on the clipboard, nothing else.
 */
public final class ClipboardFiles extends ContentProvider {
    static final String AUTHORITY = "dev.neutrino.client.clipboard";

    static File folder(Context c) { return new File(c.getCacheDir(), "clipboard"); }

    static Uri uri(Context c, File f) {
        String inside = f.getPath().substring(folder(c).getPath().length() + 1);
        return new Uri.Builder().scheme("content").authority(AUTHORITY).appendEncodedPath(Uri.encode(inside, "/")).build();
    }

    static String type(String name) {
        String ext = name.substring(name.lastIndexOf('.') + 1).toLowerCase(Locale.ROOT);
        String type = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext);
        return type == null ? "application/octet-stream" : type;
    }

    private File file(Uri uri) throws FileNotFoundException {
        try {
            File base = folder(getContext()).getCanonicalFile();
            File f = new File(base, String.valueOf(uri.getPath())).getCanonicalFile();
            if (f.getPath().startsWith(base.getPath() + "/") && f.isFile()) return f;
        } catch (IOException e) {
            // Not one of ours either.
        }
        throw new FileNotFoundException(uri.toString());
    }

    @Override public boolean onCreate() { return true; }
    @Override public String getType(Uri uri) { return type(String.valueOf(uri.getLastPathSegment())); }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (!mode.equals("r")) throw new FileNotFoundException("read only");
        return ParcelFileDescriptor.open(file(uri), ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override
    public Cursor query(Uri uri, String[] columns, String where, String[] args, String order) {
        String[] all = {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
        MatrixCursor c = new MatrixCursor(columns == null ? all : columns);
        try {
            File f = file(uri);
            MatrixCursor.RowBuilder row = c.newRow();
            for (String column : c.getColumnNames()) {
                if (column.equals(OpenableColumns.DISPLAY_NAME)) row.add(f.getName());
                else row.add(column.equals(OpenableColumns.SIZE) ? f.length() : null);
            }
        } catch (FileNotFoundException e) {
            // Gone: no rows.
        }
        return c;
    }

    @Override public Uri insert(Uri uri, ContentValues v) { throw new UnsupportedOperationException(); }
    @Override public int delete(Uri uri, String w, String[] a) { throw new UnsupportedOperationException(); }
    @Override public int update(Uri uri, ContentValues v, String w, String[] a) { throw new UnsupportedOperationException(); }
}
