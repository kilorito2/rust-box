package app.rustbox;

import android.app.Application;
import android.content.Context;
import android.content.SharedPreferences;
import android.net.ConnectivityManager;
import android.os.Handler;
import android.os.Looper;
import android.webkit.MimeTypeMap;
import java.io.File;
import java.io.IOException;
import java.util.Locale;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import org.json.JSONObject;

/** What the screens and the background work share. */
public final class App extends Application {
    static final ExecutorService IO = Executors.newFixedThreadPool(6);
    static final Handler MAIN = new Handler(Looper.getMainLooper());

    private static App app;
    private static String outbox;
    private static String saved = "";

    @Override
    public void onCreate() {
        super.onCreate();
        app = this;
        Work.start(this);
    }

    static App get() {
        return app;
    }

    static SharedPreferences prefs() {
        return app.getSharedPreferences("settings", Context.MODE_PRIVATE);
    }

    private static File box() {
        return new File(app.getFilesDir(), "box");
    }

    /** Gets the connection ready, if it wasn't. */
    static synchronized void open() throws IOException {
        if (outbox != null) {
            return;
        }
        if (!Session.exists(app)) {
            throw new IOException("this phone isn't linked yet");
        }
        JSONObject session = Session.load(app);
        outbox = Engine.ask("open", "session", session, "dir", box().getPath()).optString("outbox");
        saved = session.toString();
    }

    static File outbox() throws IOException {
        open();
        return new File(outbox);
    }

    static synchronized void link(JSONObject session) throws IOException {
        Session.save(app, session);
        outbox = null;
        open();
    }

    /** The computer may have been found at another address: the next time it's tried first. */
    static synchronized void remember() {
        if (outbox == null) {
            return;
        }
        try {
            JSONObject now = Engine.ask("session");
            if (!now.toString().equals(saved)) {
                Session.save(app, now);
                saved = now.toString();
            }
        } catch (IOException e) {
            // It will be looked for again.
        }
    }

    static synchronized void unlink() {
        Work.stop(app);
        try {
            Engine.ask("close");
        } catch (IOException e) {
            // It wasn't open.
        }
        outbox = null;
        Session.forget(app);
        prefs().edit().clear().apply();
        delete(box());
        Thumbs.clear();
    }

    static void delete(File file) {
        File[] inside = file.listFiles();
        if (inside != null) {
            for (File f : inside) {
                delete(f);
            }
        }
        file.delete();
    }

    /** Paying for the data, or something like it. */
    static boolean isMetered() {
        return app.getSystemService(ConnectivityManager.class).isActiveNetworkMetered();
    }

    static String base(String path) {
        return path.substring(path.lastIndexOf('/') + 1);
    }

    static String mime(String path) {
        String name = base(path);
        int dot = name.lastIndexOf('.');
        String type = dot < 0 ? null : MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substring(dot + 1).toLowerCase(Locale.ROOT));
        return type == null ? "application/octet-stream" : type;
    }
}
