package app.rustbox;

import android.Manifest;
import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.Context;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.provider.MediaStore;
import android.provider.MediaStore.Files.FileColumns;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.time.Instant;
import java.time.ZoneId;
import java.time.format.DateTimeFormatter;
import java.util.Locale;
import java.util.function.BooleanSupplier;

/** Copies the photos and videos of this phone to the computer. It never deletes any. */
final class Photos {
    static final String FOLDER = "Phone photos";
    private static final Uri ALL = MediaStore.Files.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY);
    private static final DateTimeFormatter MONTH = DateTimeFormatter.ofPattern("yyyy/yyyy-MM", Locale.ROOT);
    private static final Object COPYING = new Object();

    private Photos() {}

    static String[] permissions() {
        return Build.VERSION.SDK_INT >= 33
                ? new String[] {Manifest.permission.READ_MEDIA_IMAGES, Manifest.permission.READ_MEDIA_VIDEO, Manifest.permission.ACCESS_MEDIA_LOCATION}
                : new String[] {Manifest.permission.READ_EXTERNAL_STORAGE, Manifest.permission.ACCESS_MEDIA_LOCATION};
    }

    static boolean isAllowed(Context c) {
        return c.checkSelfPermission(permissions()[0]) == PackageManager.PERMISSION_GRANTED;
    }

    static boolean isOn() {
        return App.prefs().getBoolean("photos", false);
    }

    private static String which() {
        String kinds = FileColumns.MEDIA_TYPE + " IN (" + FileColumns.MEDIA_TYPE_IMAGE + "," + FileColumns.MEDIA_TYPE_VIDEO + ")";
        return App.prefs().getBoolean("photosAll", false) ? kinds : kinds + " AND " + FileColumns.RELATIVE_PATH + " LIKE 'DCIM/%'";
    }

    /** The newest one there is, to start from there. */
    static long latest(Context c) {
        try (Cursor row = c.getContentResolver().query(ALL, new String[] {FileColumns._ID}, null, null, FileColumns._ID + " DESC")) {
            return row != null && row.moveToFirst() ? row.getLong(0) : 0;
        }
    }

    static int pending(Context c) {
        if (!isOn() || !isAllowed(c)) {
            return 0;
        }
        String[] after = {String.valueOf(App.prefs().getLong("photosAfter", 0))};
        try (Cursor rows = c.getContentResolver().query(ALL, new String[] {FileColumns._ID}, which() + " AND " + FileColumns._ID + " > ?", after, null)) {
            return rows == null ? 0 : rows.getCount();
        }
    }

    /** Sends the new ones, in order. False if something is left for later. */
    static boolean send(Context c, BooleanSupplier stop) throws IOException {
        if (!isOn() || !isAllowed(c)) {
            return true;
        }
        synchronized (COPYING) {
            SharedPreferences prefs = App.prefs();
            ContentResolver files = c.getContentResolver();
            // If the phone numbers its photos again, all of them are looked at. The ones the
            // computer already has aren't sent twice.
            String numbering = MediaStore.getVersion(c, MediaStore.VOLUME_EXTERNAL_PRIMARY);
            if (!numbering.equals(prefs.getString("photosNumbering", numbering))) {
                prefs.edit().putLong("photosAfter", 0).apply();
            }
            prefs.edit().putString("photosNumbering", numbering).apply();

            String[] what = {FileColumns._ID, FileColumns.DISPLAY_NAME, FileColumns.DATE_TAKEN, FileColumns.DATE_MODIFIED};
            String[] after = {String.valueOf(prefs.getLong("photosAfter", 0))};
            try (Cursor rows = files.query(ALL, what, which() + " AND " + FileColumns._ID + " > ?", after, FileColumns._ID)) {
                while (rows != null && rows.moveToNext()) {
                    if (stop.getAsBoolean() || !isOn()) {
                        return false;
                    }
                    long id = rows.getLong(0), taken = rows.getLong(2), modified = rows.getLong(3) * 1000;
                    long when = taken > 0 ? taken : modified;
                    String month = MONTH.format(Instant.ofEpochMilli(when).atZone(ZoneId.systemDefault()));
                    String name = Engine.ask("tidy", "name", String.valueOf(rows.getString(1))).optString("name", "photo");
                    if (!one(c, ContentUris.withAppendedId(ALL, id), FOLDER + "/" + month + "/" + name, when)) {
                        return false;
                    }
                    prefs.edit().putLong("photosAfter", id).putInt("photosSent", prefs.getInt("photosSent", 0) + 1).putLong("photosAt", System.currentTimeMillis()).apply();
                }
            }
            return true;
        }
    }

    private static boolean one(Context c, Uri uri, String path, long when) throws IOException {
        // As it was taken, with the place in it: otherwise Android leaves that out.
        if (c.checkSelfPermission(Manifest.permission.ACCESS_MEDIA_LOCATION) == PackageManager.PERMISSION_GRANTED) {
            uri = MediaStore.setRequireOriginal(uri);
        }
        File copy;
        try (InputStream in = c.getContentResolver().openInputStream(uri)) {
            if (in == null) {
                return true;
            }
            copy = Outbox.copy(in, "photo");
        } catch (java.io.FileNotFoundException | SecurityException | UnsupportedOperationException e) {
            return true; // it was deleted in the meantime
        }
        try {
            Engine.ask("send", "file", copy.getName(), "path", path, "mtimeMs", when);
            return true;
        } catch (IOException e) {
            App.prefs().edit().putString("photosError", String.valueOf(e.getMessage())).apply();
            if (Outbox.isOffline(e)) {
                return false;
            }
            throw e;
        } finally {
            copy.delete();
        }
    }
}
