package app.rustbox;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.BooleanSupplier;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Files on their way to the computer. Each one is a copy next to a note that says where it
 * goes, so that they wait there if the app is closed or there is no connection.
 */
final class Outbox {
    private static final String NOTE = ".json";
    private static final AtomicInteger NEXT = new AtomicInteger();
    private static final Object SENDING = new Object();

    private Outbox() {}

    static String freshName() {
        return System.currentTimeMillis() + "-" + NEXT.incrementAndGet();
    }

    static File copy(InputStream from, String name) throws IOException {
        File to = new File(App.outbox(), name);
        try (OutputStream out = new FileOutputStream(to)) {
            byte[] data = new byte[1 << 16];
            for (int n; (n = from.read(data)) >= 0; ) {
                out.write(data, 0, n);
            }
        } catch (IOException e) {
            to.delete();
            throw e;
        }
        return to;
    }

    static void add(InputStream from, String path, long mtime) throws IOException {
        File file = copy(from, freshName());
        JSONObject note = Engine.json("path", path, "mtimeMs", mtime);
        // The note goes last: without it, the copy isn't complete.
        File temp = new File(file.getPath() + ".new");
        Files.write(temp.toPath(), note.toString().getBytes(StandardCharsets.UTF_8));
        if (!temp.renameTo(new File(file.getPath() + NOTE))) {
            file.delete();
            throw new IOException("there is no room on this phone");
        }
    }

    private static File[] notes() throws IOException {
        File[] notes = App.outbox().listFiles((dir, name) -> name.endsWith(NOTE));
        if (notes == null) {
            return new File[0];
        }
        Arrays.sort(notes);
        return notes;
    }

    private static JSONObject read(File note) throws IOException {
        try {
            return new JSONObject(new String(Files.readAllBytes(note.toPath()), StandardCharsets.UTF_8));
        } catch (JSONException e) {
            throw new IOException(e);
        }
    }

    private static File content(File note) {
        String path = note.getPath();
        return new File(path.substring(0, path.length() - NOTE.length()));
    }

    static JSONArray list() throws IOException {
        JSONArray all = new JSONArray();
        for (File note : notes()) {
            try {
                JSONObject row = read(note);
                all.put(Engine.json("id", content(note).getName(), "path", row.optString("path"), "size", content(note).length(), "error", row.optString("error")));
            } catch (IOException e) {
                // It has just been sent.
            }
        }
        return all;
    }

    static void cancel(String id) throws IOException {
        for (File note : notes()) {
            if (content(note).getName().equals(id)) {
                note.delete();
                content(note).delete();
            }
        }
    }

    static boolean isEmpty() throws IOException {
        return notes().length == 0;
    }

    /** Sends everything. False if something is left for later. */
    static boolean send(BooleanSupplier stop) throws IOException {
        synchronized (SENDING) {
            boolean all = true;
            while (true) {
                File next = null;
                JSONObject row = null;
                for (File note : notes()) {
                    row = read(note);
                    if (row.optString("error").isEmpty()) {
                        next = note;
                        break;
                    }
                }
                if (next == null) {
                    return all;
                }
                if (stop.getAsBoolean()) {
                    return false;
                }
                File file = content(next);
                try {
                    Engine.ask("send", "file", file.getName(), "path", row.optString("path"), "mtimeMs", row.optLong("mtimeMs"));
                    next.delete();
                    file.delete();
                } catch (IOException e) {
                    if (!next.exists()) {
                        continue; // it was canceled
                    }
                    if (isOffline(e)) {
                        return false;
                    }
                    // This one has a problem of its own: the others go on.
                    all = false;
                    File temp = new File(file.getPath() + ".new");
                    JSONObject with = Engine.json("path", row.optString("path"), "mtimeMs", row.optLong("mtimeMs"), "error", String.valueOf(e.getMessage()));
                    Files.write(temp.toPath(), with.toString().getBytes(StandardCharsets.UTF_8));
                    temp.renameTo(next);
                }
            }
        }
    }

    /** Tries again what failed. */
    static void forgive() throws IOException {
        for (File note : notes()) {
            JSONObject row = read(note);
            if (row.remove("error") != null) {
                Files.write(note.toPath(), row.toString().getBytes(StandardCharsets.UTF_8));
            }
        }
    }

    static boolean isOffline(IOException e) {
        return String.valueOf(e.getMessage()).startsWith("can't reach the device");
    }

    static InputStream open(File file) throws IOException {
        return new FileInputStream(file);
    }
}
