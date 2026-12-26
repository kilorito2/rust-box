package app.rustbox;

import android.content.res.AssetFileDescriptor;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.graphics.Point;
import android.net.Uri;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import android.provider.DocumentsContract.Root;
import android.provider.DocumentsProvider;
import java.io.ByteArrayInputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import org.json.JSONArray;
import org.json.JSONObject;

/** The folder as one more place in the system's file picker. A document is known by "/" and its path. */
public final class Documents extends DocumentsProvider {
    private static final String AUTHORITY = "app.rustbox.documents";
    private static final String TOP = "/";
    private static final String[] ROOT = {Root.COLUMN_ROOT_ID, Root.COLUMN_DOCUMENT_ID, Root.COLUMN_TITLE, Root.COLUMN_SUMMARY, Root.COLUMN_ICON, Root.COLUMN_FLAGS};
    private static final String[] DOCUMENT = {Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE, Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED, Document.COLUMN_FLAGS};

    /** What was listed last, because the system asks for each one again. */
    private final Map<String, JSONObject> seen = new ConcurrentHashMap<>();

    /** Its entry comes and goes with the link. */
    static void changed() {
        App.get().getContentResolver().notifyChange(DocumentsContract.buildRootsUri(AUTHORITY), null);
    }

    private static FileNotFoundException failed(IOException e) {
        FileNotFoundException out = new FileNotFoundException(e.getMessage());
        out.initCause(e);
        return out;
    }

    private static String parent(String path) {
        int slash = path.lastIndexOf('/');
        return slash < 0 ? "" : path.substring(0, slash);
    }

    private static String inside(String folder, String name) {
        return folder.isEmpty() ? name : folder + "/" + name;
    }

    private void touched(String path) {
        seen.clear();
        Uri list = DocumentsContract.buildChildDocumentsUri(AUTHORITY, TOP + parent(path));
        getContext().getContentResolver().notifyChange(list, null);
    }

    private JSONArray list(String what, Object... ask) throws IOException {
        App.open();
        JSONArray files = Engine.ask(what, ask).optJSONArray("files");
        if (seen.size() > 5000) {
            seen.clear();
        }
        for (int i = 0; i < files.length(); i++) {
            seen.put(files.optJSONObject(i).optString("path"), files.optJSONObject(i));
        }
        return files;
    }

    private JSONObject look(String path) throws IOException {
        JSONObject known = seen.get(path);
        if (known == null) {
            list("list", "path", parent(path));
            known = seen.get(path);
        }
        if (known == null) {
            throw new FileNotFoundException("that is no longer there");
        }
        return known;
    }

    private static void add(MatrixCursor out, JSONObject e) {
        String path = e.optString("path");
        boolean dir = e.optBoolean("isDir");
        String type = dir ? Document.MIME_TYPE_DIR : App.mime(path);
        int flags = Document.FLAG_SUPPORTS_DELETE | Document.FLAG_SUPPORTS_RENAME | (dir ? Document.FLAG_DIR_SUPPORTS_CREATE : Document.FLAG_SUPPORTS_WRITE);
        if (type.startsWith("image/")) {
            flags |= Document.FLAG_SUPPORTS_THUMBNAIL;
        }
        out.newRow().add(Document.COLUMN_DOCUMENT_ID, TOP + path).add(Document.COLUMN_DISPLAY_NAME, App.base(path)).add(Document.COLUMN_MIME_TYPE, type)
                .add(Document.COLUMN_SIZE, dir ? null : e.optLong("size")).add(Document.COLUMN_LAST_MODIFIED, dir ? null : e.optLong("mtimeMs")).add(Document.COLUMN_FLAGS, flags);
    }

    @Override
    public Cursor queryRoots(String[] columns) {
        MatrixCursor out = new MatrixCursor(columns == null ? ROOT : columns);
        if (Session.exists(getContext())) {
            out.newRow().add(Root.COLUMN_ROOT_ID, "box").add(Root.COLUMN_DOCUMENT_ID, TOP).add(Root.COLUMN_TITLE, "Rust Box").add(Root.COLUMN_ICON, R.mipmap.icon)
                    .add(Root.COLUMN_SUMMARY, "Your folder").add(Root.COLUMN_FLAGS, Root.FLAG_SUPPORTS_CREATE | Root.FLAG_SUPPORTS_SEARCH | Root.FLAG_SUPPORTS_IS_CHILD);
        }
        return out;
    }

    @Override
    public Cursor queryDocument(String id, String[] columns) throws FileNotFoundException {
        MatrixCursor out = new MatrixCursor(columns == null ? DOCUMENT : columns);
        if (id.equals(TOP)) {
            out.newRow().add(Document.COLUMN_DOCUMENT_ID, TOP).add(Document.COLUMN_DISPLAY_NAME, "Rust Box").add(Document.COLUMN_MIME_TYPE, Document.MIME_TYPE_DIR)
                    .add(Document.COLUMN_FLAGS, Document.FLAG_DIR_SUPPORTS_CREATE);
            return out;
        }
        try {
            add(out, look(id.substring(1)));
        } catch (IOException e) {
            throw failed(e);
        }
        return out;
    }

    private Cursor all(String[] columns, JSONArray files) {
        MatrixCursor out = new MatrixCursor(columns == null ? DOCUMENT : columns);
        for (int i = 0; i < files.length(); i++) {
            add(out, files.optJSONObject(i));
        }
        return out;
    }

    @Override
    public Cursor queryChildDocuments(String parent, String[] columns, String order) throws FileNotFoundException {
        try {
            Cursor out = all(columns, list("list", "path", parent.substring(1)));
            out.setNotificationUri(getContext().getContentResolver(), DocumentsContract.buildChildDocumentsUri(AUTHORITY, parent));
            return out;
        } catch (IOException e) {
            throw failed(e);
        }
    }

    @Override
    public Cursor querySearchDocuments(String root, String text, String[] columns) throws FileNotFoundException {
        try {
            return all(columns, list("search", "text", text));
        } catch (IOException e) {
            throw failed(e);
        }
    }

    @Override
    public boolean isChildDocument(String parent, String id) {
        return parent.equals(TOP) || id.startsWith(parent + "/");
    }

    @Override
    public ParcelFileDescriptor openDocument(String id, String mode, CancellationSignal signal) throws FileNotFoundException {
        String path = id.substring(1);
        try {
            App.open();
            boolean writes = mode.contains("w");
            boolean fresh = writes && !mode.contains("r") && !mode.contains("a");
            JSONObject now = fresh ? look(path) : Engine.ask("fetch", "path", path);
            if (!writes) {
                return ParcelFileDescriptor.open(new File(now.optString("file")), ParcelFileDescriptor.MODE_READ_ONLY);
            }
            // The other app writes on a copy, which becomes a new version when it's done.
            String name = "edit-" + Outbox.freshName();
            File copy;
            if (fresh) {
                copy = Outbox.copy(new ByteArrayInputStream(new byte[0]), name);
            } else {
                try (FileInputStream in = new FileInputStream(now.optString("file"))) {
                    copy = Outbox.copy(in, name);
                }
            }
            long version = now.optLong("version");
            return ParcelFileDescriptor.open(copy, ParcelFileDescriptor.parseMode(mode), App.MAIN, problem -> App.IO.execute(() -> {
                try {
                    if (problem == null) {
                        Engine.ask("send", "file", name, "path", path, "version", version);
                    }
                    copy.delete();
                } catch (IOException e) {
                    try (FileInputStream in = new FileInputStream(copy)) {
                        Outbox.add(in, path, 0); // it goes when there is a connection
                        copy.delete();
                        Work.send(App.get());
                    } catch (IOException again) {
                        // The copy stays in the outbox.
                    }
                }
                touched(path);
            }));
        } catch (IOException e) {
            throw failed(e);
        }
    }

    @Override
    public AssetFileDescriptor openDocumentThumbnail(String id, Point size, CancellationSignal signal) throws FileNotFoundException {
        try {
            App.open();
            JSONObject e = look(id.substring(1));
            File file = Thumbs.of(e.optString("path"), e.optLong("version"), e.optLong("size"), Thumbs.SMALL);
            return new AssetFileDescriptor(ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY), 0, AssetFileDescriptor.UNKNOWN_LENGTH);
        } catch (IOException e) {
            throw failed(e);
        }
    }

    @Override
    public String createDocument(String parent, String type, String name) throws FileNotFoundException {
        try {
            App.open();
            String path = inside(parent.substring(1), Engine.ask("tidy", "name", name).optString("name"));
            if (type.equals(Document.MIME_TYPE_DIR)) {
                Engine.ask("folder", "path", path);
            } else {
                File empty = Outbox.copy(new ByteArrayInputStream(new byte[0]), "edit-" + Outbox.freshName());
                try {
                    path = Engine.ask("send", "file", empty.getName(), "path", path).optString("path");
                } finally {
                    empty.delete();
                }
            }
            touched(path);
            return TOP + path;
        } catch (IOException e) {
            throw failed(e);
        }
    }

    @Override
    public void deleteDocument(String id) throws FileNotFoundException {
        try {
            App.open();
            Engine.ask("remove", "path", id.substring(1));
        } catch (IOException e) {
            throw failed(e);
        }
        touched(id.substring(1));
        revokeDocumentPermission(id);
    }

    @Override
    public String renameDocument(String id, String name) throws FileNotFoundException {
        String path = id.substring(1);
        try {
            App.open();
            String to = inside(parent(path), Engine.ask("tidy", "name", name).optString("name"));
            Engine.ask("rename", "path", path, "to", to);
            touched(path);
            return TOP + to;
        } catch (IOException e) {
            throw failed(e);
        }
    }

    @Override
    public boolean onCreate() {
        return true;
    }
}
