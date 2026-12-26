package app.rustbox;

import android.graphics.Bitmap;
import android.graphics.ImageDecoder;
import android.media.MediaMetadataRetriever;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.concurrent.Semaphore;

/** Small versions of the pictures. The server doesn't make them, because it may not be able to see them. */
final class Thumbs {
    static final int SMALL = 360;
    static final int LARGE = 2200;
    /** Larger ones aren't brought just to show them in a list. */
    private static final long MAX = 30L << 20;
    private static final Semaphore TURNS = new Semaphore(3);

    private Thumbs() {}

    private static File dir() {
        return new File(App.get().getCacheDir(), "thumbs");
    }

    static void clear() {
        App.delete(dir());
    }

    private static String code(String text) {
        try {
            byte[] sum = MessageDigest.getInstance("SHA-256").digest(text.getBytes(StandardCharsets.UTF_8));
            StringBuilder out = new StringBuilder();
            for (int i = 0; i < 16; i++) {
                out.append(String.format("%02x", sum[i]));
            }
            return out.toString();
        } catch (NoSuchAlgorithmException e) {
            throw new IllegalStateException(e);
        }
    }

    /** A picture of at most that size. `length` is what the whole file takes. */
    static File of(String path, long version, long length, int size) throws IOException {
        File known = new File(dir(), code(path + "\n" + version) + "-" + size + ".jpg");
        if (known.exists()) {
            return known;
        }
        boolean video = App.mime(path).startsWith("video/");
        if (size == SMALL && (length > MAX || App.isMetered()) && !isHere(path)) {
            throw new IOException("it isn't worth bringing it");
        }
        TURNS.acquireUninterruptibly();
        try {
            File file = new File(Engine.ask("fetch", "path", path).optString("file"));
            Bitmap picture = video ? frame(file, size) : decode(file, size);
            dir().mkdirs();
            File temp = File.createTempFile("new", null, dir());
            try (FileOutputStream out = new FileOutputStream(temp)) {
                picture.compress(Bitmap.CompressFormat.JPEG, size == SMALL ? 80 : 90, out);
            }
            picture.recycle();
            temp.renameTo(known);
            return known;
        } finally {
            TURNS.release();
        }
    }

    private static boolean isHere(String path) throws IOException {
        org.json.JSONArray kept = Engine.ask("kept").optJSONArray("files");
        for (int i = 0; kept != null && i < kept.length(); i++) {
            if (kept.optJSONObject(i).optString("path").equals(path)) {
                return true;
            }
        }
        return false;
    }

    private static Bitmap decode(File file, int size) throws IOException {
        return ImageDecoder.decodeBitmap(ImageDecoder.createSource(file), (decoder, info, source) -> {
            int large = Math.max(info.getSize().getWidth(), info.getSize().getHeight());
            if (large > size) {
                double k = (double) size / large;
                decoder.setTargetSize(Math.max(1, (int) (info.getSize().getWidth() * k)), Math.max(1, (int) (info.getSize().getHeight() * k)));
            }
            decoder.setAllocator(ImageDecoder.ALLOCATOR_SOFTWARE);
        });
    }

    private static Bitmap frame(File file, int size) throws IOException {
        MediaMetadataRetriever video = new MediaMetadataRetriever();
        try {
            video.setDataSource(file.getPath());
            Bitmap frame = video.getScaledFrameAtTime(-1, MediaMetadataRetriever.OPTION_CLOSEST_SYNC, size, size);
            if (frame == null) {
                throw new IOException("it has no picture");
            }
            return frame;
        } catch (RuntimeException e) {
            throw new IOException(e);
        } finally {
            video.release();
        }
    }
}
