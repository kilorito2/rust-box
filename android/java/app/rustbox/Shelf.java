package app.rustbox;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import java.io.File;
import java.io.FileNotFoundException;
import java.util.List;

/** Lets another app read a file that was opened from here. The address says which content it is. */
public final class Shelf extends ContentProvider {
    /** `file` is where the engine left it, named by its hash. */
    static Uri address(File file, String path) {
        return new Uri.Builder().scheme("content").authority("app.rustbox.shelf").appendPath(file.getName()).appendPath(App.base(path)).build();
    }

    private File file(Uri uri) throws FileNotFoundException {
        List<String> parts = uri.getPathSegments();
        if (parts.size() != 2 || !parts.get(0).matches("[0-9a-f]{64}")) {
            throw new FileNotFoundException();
        }
        return new File(getContext().getFilesDir(), "box/files/" + parts.get(0));
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (!mode.equals("r")) {
            throw new FileNotFoundException("it can only be read");
        }
        return ParcelFileDescriptor.open(file(uri), ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override
    public Cursor query(Uri uri, String[] columns, String where, String[] args, String order) {
        String[] known = {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
        MatrixCursor out = new MatrixCursor(columns == null ? known : columns);
        try {
            MatrixCursor.RowBuilder row = out.newRow();
            long size = file(uri).length();
            for (String column : out.getColumnNames()) {
                row.add(column, column.equals(known[0]) ? uri.getLastPathSegment() : column.equals(known[1]) ? size : null);
            }
        } catch (FileNotFoundException e) {
            return null;
        }
        return out;
    }

    @Override
    public String getType(Uri uri) {
        return App.mime(String.valueOf(uri.getLastPathSegment()));
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int delete(Uri uri, String where, String[] args) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int update(Uri uri, ContentValues values, String where, String[] args) {
        throw new UnsupportedOperationException();
    }
}
