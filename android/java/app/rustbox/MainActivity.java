package app.rustbox;

import android.Manifest;
import android.app.Activity;
import android.content.ClipData;
import android.content.ComponentName;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.provider.DocumentsContract;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import android.view.HapticFeedbackConstants;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import android.widget.Toast;
import java.io.ByteArrayInputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.ref.WeakReference;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/** The only screen: the interface is a page inside the app, which can't reach the network. */
public final class MainActivity extends Activity {
    private static final String HOME = "https://rustbox.internal/";
    /** The page uses what Chrome 111, from March 2023, already had. */
    private static final int OLDEST_BROWSER = 111;
    private static final int PICK = 1;
    private static final int SCAN = 2;
    private static final int ASK_PHOTOS = 3;
    private static final int ASK_NOTICES = 4;

    private static WeakReference<MainActivity> current = new WeakReference<>(null);

    private WebView web;
    private String pickFolder = "";
    /** What another app shared, until the person chooses where it goes. */
    private final List<Uri> shared = new ArrayList<>();
    private String sharedText;

    // --- Life

    /** The page goes under the system bars, and is told how much they take. */
    static void wholeScreen(Window window) {
        window.getDecorView().setSystemUiVisibility(View.SYSTEM_UI_FLAG_LAYOUT_STABLE | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
        window.setNavigationBarContrastEnforced(false);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        current = new WeakReference<>(this);
        wholeScreen(getWindow());
        web = new WebView(this);
        web.setBackgroundColor(getColor(R.color.page));
        web.setOverScrollMode(View.OVER_SCROLL_NEVER);
        WebSettings settings = web.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setBlockNetworkLoads(false); // nothing gets past `answer`
        settings.setTextZoom((int) (100 * getResources().getConfiguration().fontScale));
        web.setWebViewClient(new Client());
        web.addJavascriptInterface(new Bridge(), "Host");

        FrameLayout all = new FrameLayout(this);
        all.setBackgroundColor(getColor(R.color.page));
        all.addView(web);
        all.setOnApplyWindowInsetsListener((v, insets) -> {
            float dp = getResources().getDisplayMetrics().density;
            int keyboard = Build.VERSION.SDK_INT >= 30 ? insets.getInsets(WindowInsets.Type.ime()).bottom : 0;
            int bottom = Build.VERSION.SDK_INT >= 30 ? insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout()).bottom : insets.getSystemWindowInsetBottom();
            all.setPadding(insets.getSystemWindowInsetLeft(), 0, insets.getSystemWindowInsetRight(), keyboard);
            hasKeyboard = keyboard > 0;
            insetTop = insets.getSystemWindowInsetTop() / dp;
            insetBottom = hasKeyboard ? 0 : bottom / dp;
            tellInsets();
            return insets;
        });
        setContentView(all);
        take(getIntent());
        android.content.pm.PackageInfo browser = WebView.getCurrentWebViewPackage();
        if (browser != null && major(browser.versionName) < OLDEST_BROWSER) {
            all.addView(tooOld(browser.packageName));
            bars((getResources().getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK) != Configuration.UI_MODE_NIGHT_YES);
            return;
        }
        web.loadUrl(HOME);
    }

    private static int major(String version) {
        try {
            return Integer.parseInt(version.split("\\.")[0]);
        } catch (RuntimeException e) {
            return Integer.MAX_VALUE; // somebody else's build: better to try
        }
    }

    /** The part of Android that shows the screens is updated apart, and some phones never did it. */
    private View tooOld(String browser) {
        android.widget.TextView text = new android.widget.TextView(this);
        text.setText(R.string.too_old);
        text.setTextSize(17);
        android.widget.Button update = new android.widget.Button(this);
        update.setText(R.string.update);
        update.setOnClickListener(v -> {
            try {
                startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("market://details?id=" + browser)));
            } catch (android.content.ActivityNotFoundException e) {
                Toast.makeText(this, R.string.no_store, Toast.LENGTH_LONG).show();
            }
        });
        android.widget.LinearLayout box = new android.widget.LinearLayout(this);
        box.setOrientation(android.widget.LinearLayout.VERTICAL);
        box.setGravity(android.view.Gravity.CENTER);
        int space = (int) (28 * getResources().getDisplayMetrics().density);
        box.setPadding(space, space, space, space);
        text.setPadding(0, 0, 0, space);
        box.addView(text);
        box.addView(update, new android.widget.LinearLayout.LayoutParams(-2, -2));
        return box;
    }

    private float insetTop, insetBottom;
    private boolean hasKeyboard;

    private void tellInsets() {
        run("window.insets&&insets(" + insetTop + "," + insetBottom + "," + hasKeyboard + ")");
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        take(intent);
        event("shared", waiting());
    }

    @Override
    protected void onResume() {
        super.onResume();
        web.onResume();
        event("resumed", new JSONObject());
    }

    @Override
    protected void onPause() {
        super.onPause();
        web.onPause();
        App.IO.execute(App::remember);
    }

    @Override
    protected void onDestroy() {
        web.destroy();
        super.onDestroy();
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onBackPressed() {
        web.evaluateJavascript("window.back?back():false", handled -> {
            if (!"true".equals(handled)) {
                moveTaskToBack(true);
            }
        });
    }

    @Override
    public void onConfigurationChanged(Configuration now) {
        super.onConfigurationChanged(now);
        web.getSettings().setTextZoom((int) (100 * now.fontScale));
    }

    // --- Shared from other apps

    private void take(Intent intent) {
        if (intent == null || intent.getAction() == null || !intent.getAction().startsWith(Intent.ACTION_SEND) || intent.getBooleanExtra("taken", false)) {
            return;
        }
        intent.putExtra("taken", true);
        shared.clear();
        sharedText = null;
        if (Intent.ACTION_SEND_MULTIPLE.equals(intent.getAction())) {
            ArrayList<Uri> many = intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
            if (many != null) {
                shared.addAll(many);
            }
        } else {
            Uri one = intent.getParcelableExtra(Intent.EXTRA_STREAM);
            if (one != null) {
                shared.add(one);
            } else {
                sharedText = intent.getStringExtra(Intent.EXTRA_TEXT);
            }
        }
        // Only what the other app gave away on purpose, never this app's own files.
        shared.removeIf(uri -> !ContentResolver.SCHEME_CONTENT.equals(uri.getScheme()) || String.valueOf(uri.getAuthority()).endsWith("app.rustbox.shelf"));
    }

    private JSONObject waiting() {
        return Engine.json("count", shared.size() + (sharedText == null ? 0 : 1));
    }

    /** Copies something from another app into the outbox. */
    private void bring(Uri uri, String folder) throws IOException {
        String name = null;
        long when = 0;
        try (Cursor row = getContentResolver().query(uri, null, null, null, null)) {
            if (row != null && row.moveToFirst()) {
                int at = row.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                name = at < 0 ? null : row.getString(at);
                at = row.getColumnIndex(DocumentsContract.Document.COLUMN_LAST_MODIFIED);
                when = at < 0 || row.isNull(at) ? 0 : row.getLong(at);
            }
        } catch (RuntimeException e) {
            // It goes without its name.
        }
        if (name == null || name.isEmpty()) {
            name = String.valueOf(uri.getLastPathSegment());
        }
        if (name.lastIndexOf('.') < 0) {
            String more = android.webkit.MimeTypeMap.getSingleton().getExtensionFromMimeType(getContentResolver().getType(uri));
            name = more == null ? name : name + "." + more;
        }
        name = Engine.ask("tidy", "name", name).optString("name");
        try (InputStream in = getContentResolver().openInputStream(uri)) {
            if (in == null) {
                throw new IOException("that file can't be read");
            }
            Outbox.add(in, folder.isEmpty() ? name : folder + "/" + name, when);
        } catch (SecurityException e) {
            throw new IOException("the other app doesn't let that file be read", e);
        }
    }

    private void bringAll(List<Uri> files, String folder) {
        App.IO.execute(() -> {
            String problem = null;
            for (Uri uri : files) {
                try {
                    bring(uri, folder);
                    event("moved", new JSONObject());
                } catch (IOException e) {
                    problem = e.getMessage();
                }
            }
            Work.send(this);
            event("moved", problem == null ? new JSONObject() : Engine.json("error", problem));
        });
    }

    // --- Answers of other screens

    @Override
    protected void onActivityResult(int code, int result, Intent data) {
        if (result != RESULT_OK || data == null) {
            return;
        }
        if (code == SCAN) {
            event("scanned", Engine.json("code", data.getStringExtra("code")));
        } else if (code == PICK) {
            List<Uri> files = new ArrayList<>();
            ClipData many = data.getClipData();
            for (int i = 0; many != null && i < many.getItemCount(); i++) {
                files.add(many.getItemAt(i).getUri());
            }
            if (many == null && data.getData() != null) {
                files.add(data.getData());
            }
            bringAll(files, pickFolder);
            askNotices(); // now there is something to tell, and it doesn't cover what is being chosen
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] names, int[] results) {
        if (code == ASK_PHOTOS) {
            boolean ok = Photos.isAllowed(this);
            App.prefs().edit().putBoolean("photos", ok).apply();
            Work.photos(this);
            event("photos", Engine.json("isAllowed", ok));
        }
    }

    // --- The page

    private void run(String code) {
        App.MAIN.post(() -> {
            if (!isDestroyed()) {
                web.evaluateJavascript(code, null);
            }
        });
    }

    private void event(String name, JSONObject what) {
        run("window.on&&on(" + JSONObject.quote(name) + "," + what + ")");
    }

    /** Says something to the page, if it's there. */
    static void tell(String name) {
        MainActivity a = current.get();
        if (a != null) {
            a.event(name, new JSONObject());
        }
    }

    final class Bridge {
        /** The answer arrives at `done` in the page. */
        @JavascriptInterface
        public void call(int id, String what, String ask) {
            App.IO.execute(() -> {
                String answer;
                boolean ok = true;
                try {
                    JSONObject asked = new JSONObject(ask);
                    JSONObject out;
                    if (what.startsWith("app.")) {
                        out = own(what.substring(4), asked);
                    } else {
                        App.open();
                        out = Engine.ask(what, asked);
                    }
                    answer = out.toString();
                } catch (IOException | JSONException | RuntimeException e) {
                    ok = false;
                    answer = JSONObject.quote(e.getMessage() == null ? "internal error" : e.getMessage());
                }
                // Two characters that JSON allows and JavaScript didn't.
                run("window.done&&done(" + id + "," + ok + "," + answer.replace("\u2028", "\\u2028").replace("\u2029", "\\u2029") + ")");
            });
        }
    }

    private JSONObject start() {
        return Engine.json("isLinked", Session.exists(this), "name", deviceName(), "version", version(), "shared", waiting().optInt("count"), "photos", photos());
    }

    private String version() {
        try {
            return getPackageManager().getPackageInfo(getPackageName(), 0).versionName;
        } catch (PackageManager.NameNotFoundException e) {
            return "";
        }
    }

    private String deviceName() {
        String name = android.provider.Settings.Global.getString(getContentResolver(), android.provider.Settings.Global.DEVICE_NAME);
        String clean = (name == null ? Build.MODEL : name).replaceAll("[^\\p{L}\\p{N} ._-]", "").trim();
        clean = clean.substring(0, Math.min(clean.length(), 40)).replaceAll("^[^\\p{L}\\p{N}]+|[^\\p{L}\\p{N}_-]+$", "");
        return clean.isEmpty() ? "Phone" : clean;
    }

    private JSONObject photos() {
        android.content.SharedPreferences p = App.prefs();
        return Engine.json("isOn", Photos.isOn(), "isAllowed", Photos.isAllowed(this), "onlyWifi", p.getBoolean("photosWifi", true), "all", p.getBoolean("photosAll", false), "sent",
                p.getInt("photosSent", 0), "at", p.getLong("photosAt", 0), "pending", Photos.pending(this), "error", p.getString("photosError", ""), "folder", Photos.FOLDER);
    }

    /** What the page asks of the phone, not of the computer. */
    private JSONObject own(String what, JSONObject ask) throws IOException {
        JSONObject none = new JSONObject();
        String path = ask.optString("path");
        switch (what) {
            case "start":
                return start();
            case "link":
                App.link(Engine.ask("pair", ask));
                Documents.changed();
                return none;
            case "unlink":
                App.unlink();
                Documents.changed();
                return none;
            case "scan":
                startActivityForResult(new Intent(this, ScanActivity.class), SCAN);
                return none;
            case "pick":
                pickFolder = path;
                Intent pick = new Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*").putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
                if (ask.optBoolean("photos")) {
                    pick.setType("image/*").putExtra(Intent.EXTRA_MIME_TYPES, new String[] {"image/*", "video/*"});
                    if (Build.VERSION.SDK_INT >= 33) {
                        pick = new Intent(MediaStore.ACTION_PICK_IMAGES).putExtra(MediaStore.EXTRA_PICK_IMAGES_MAX, Math.min(100, MediaStore.getPickImagesMaxLimit()));
                    }
                }
                startActivityForResult(pick, PICK);
                return none;
            case "shared":
                List<Uri> files = new ArrayList<>(shared);
                String text = sharedText;
                shared.clear();
                sharedText = null;
                if (ask.optBoolean("save")) {
                    if (text != null) {
                        String name = "Note " + new java.text.SimpleDateFormat("yyyy-MM-dd HH.mm.ss", java.util.Locale.ROOT).format(new java.util.Date()) + ".txt";
                        Outbox.add(new ByteArrayInputStream(text.getBytes(java.nio.charset.StandardCharsets.UTF_8)), path.isEmpty() ? name : path + "/" + name, 0);
                    }
                    bringAll(files, path);
                }
                return none;
            case "open":
                show(new Intent(Intent.ACTION_VIEW), List.of(path));
                return none;
            case "share":
                JSONArray paths = ask.optJSONArray("paths");
                List<String> all = new ArrayList<>();
                for (int i = 0; paths != null && i < paths.length(); i++) {
                    all.add(paths.optString(i));
                }
                show(new Intent(all.size() > 1 ? Intent.ACTION_SEND_MULTIPLE : Intent.ACTION_SEND), all);
                return none;
            case "save":
                save(path);
                return none;
            case "outbox":
                return Engine.json("files", Outbox.list(), "going", Engine.ask("going").optJSONArray("files"));
            case "retry":
                Outbox.forgive();
                Work.send(this);
                return none;
            case "cancel":
                Outbox.cancel(ask.optString("id"));
                return none;
            case "photos":
                setPhotos(ask);
                return photos();
            case "bars":
                boolean light = ask.optBoolean("isLight");
                App.MAIN.post(() -> bars(light));
                return none;
            case "versions":
                startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("https://github.com/kilorito2/rust-box/releases")));
                return none;
            case "tick":
                App.MAIN.post(() -> web.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS));
                return none;
            case "clear":
                App.open();
                Engine.ask("clear");
                Thumbs.clear();
                return none;
            default:
                throw new IOException("internal error: " + what);
        }
    }

    @SuppressWarnings("deprecation")
    private void bars(boolean light) {
        View top = getWindow().getDecorView();
        int dark = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
        top.setSystemUiVisibility(light ? top.getSystemUiVisibility() | dark : top.getSystemUiVisibility() & ~dark);
    }

    private void askNotices() {
        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED && !App.prefs().getBoolean("askedNotices", false)) {
            App.prefs().edit().putBoolean("askedNotices", true).apply();
            requestPermissions(new String[] {Manifest.permission.POST_NOTIFICATIONS}, ASK_NOTICES);
        }
    }

    private void setPhotos(JSONObject ask) {
        android.content.SharedPreferences.Editor edit = App.prefs().edit();
        if (ask.has("onlyWifi")) {
            edit.putBoolean("photosWifi", ask.optBoolean("onlyWifi"));
        }
        if (ask.has("all")) {
            // The ones that were left out before have to be looked at. None is sent twice.
            edit.putBoolean("photosAll", ask.optBoolean("all")).putLong("photosAfter", ask.optBoolean("all") ? App.prefs().getLong("photosFrom", 0) : App.prefs().getLong("photosAfter", 0));
        }
        if (ask.has("isOn")) {
            boolean on = ask.optBoolean("isOn");
            if (on) {
                long from = ask.optBoolean("onlyNew") && Photos.isAllowed(this) ? Photos.latest(this) : 0;
                edit.putLong("photosFrom", from).putLong("photosAfter", from).putInt("photosSent", 0).remove("photosError");
            }
            if (on && !Photos.isAllowed(this)) {
                requestPermissions(Photos.permissions(), ASK_PHOTOS);
            } else {
                edit.putBoolean("photos", on);
            }
        }
        edit.apply();
        Work.photos(this);
    }

    /** Hands files to the app that the person chooses. */
    private void show(Intent intent, List<String> paths) throws IOException {
        App.open();
        ArrayList<Uri> uris = new ArrayList<>();
        String type = null;
        for (String path : paths) {
            uris.add(Shelf.address(new File(Engine.ask("fetch", "path", path).optString("file")), path));
            String one = App.mime(path);
            type = type == null || type.equals(one) ? one : "*/*";
        }
        ClipData all = new ClipData("", new String[] {type}, new ClipData.Item(uris.get(0)));
        uris.stream().skip(1).forEach(uri -> all.addItem(new ClipData.Item(uri)));
        intent.setClipData(all);
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        boolean view = Intent.ACTION_VIEW.equals(intent.getAction());
        if (view) {
            intent.setDataAndType(uris.get(0), type);
        } else if (uris.size() > 1) {
            intent.setType(type).putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris);
        } else {
            intent.setType(type).putExtra(Intent.EXTRA_STREAM, uris.get(0));
        }
        if (view && intent.resolveActivity(getPackageManager()) == null) {
            throw new IOException("no app on this phone opens this kind of file: you can share it or save it");
        }
        Intent chooser = Intent.createChooser(intent, null).putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, new ComponentName[] {getComponentName()});
        App.MAIN.post(() -> startActivity(view ? intent : chooser));
    }

    /** Leaves a copy in the phone's downloads. */
    private void save(String path) throws IOException {
        File file = new File(Engine.ask("fetch", "path", path).optString("file"));
        ContentValues row = new ContentValues();
        row.put(MediaStore.MediaColumns.DISPLAY_NAME, App.base(path));
        row.put(MediaStore.MediaColumns.MIME_TYPE, App.mime(path));
        row.put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS);
        row.put(MediaStore.MediaColumns.IS_PENDING, 1);
        Uri to = getContentResolver().insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, row);
        if (to == null) {
            throw new IOException("the file couldn't be saved on this phone");
        }
        try (InputStream in = new FileInputStream(file); OutputStream out = getContentResolver().openOutputStream(to)) {
            byte[] data = new byte[1 << 16];
            for (int n; (n = in.read(data)) >= 0; ) {
                out.write(data, 0, n);
            }
        } catch (IOException e) {
            getContentResolver().delete(to, null, null);
            throw e;
        }
        row.clear();
        row.put(MediaStore.MediaColumns.IS_PENDING, 0);
        getContentResolver().update(to, row, null, null);
    }

    /** Hands the page its own files and the pictures. Everything else is refused. */
    private final class Client extends WebViewClient {
        private WebResourceResponse answer(int code, String type, InputStream body) {
            Map<String, String> headers = Map.of("Cache-Control", code == 200 && type.startsWith("image/jpeg") ? "max-age=31536000" : "no-store", "X-Content-Type-Options", "nosniff");
            return new WebResourceResponse(type, type.startsWith("text/") ? "utf-8" : null, code, code == 200 ? "OK" : "Not found", headers, body);
        }

        @Override
        public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
            Uri uri = request.getUrl();
            WebResourceResponse none = answer(404, "text/plain", new ByteArrayInputStream(new byte[0]));
            if (!uri.toString().startsWith(HOME) || !request.getMethod().equals("GET")) {
                return none;
            }
            String name = String.valueOf(uri.getPath()).substring(1);
            if (name.equals("picture")) {
                String path = String.valueOf(uri.getQueryParameter("path"));
                long version = number(uri, "version"), size = number(uri, "size");
                int side = "1".equals(uri.getQueryParameter("large")) ? Thumbs.LARGE : Thumbs.SMALL;
                // It's prepared when it's read, so as not to hold up the rest of the page.
                return answer(200, "image/jpeg", new Late(() -> {
                    App.open();
                    return new FileInputStream(Thumbs.of(path, version, size, side));
                }));
            }
            name = name.isEmpty() ? "index.html" : name;
            String type = name.endsWith(".html") ? "text/html" : name.endsWith(".js") ? "text/javascript" : name.endsWith(".css") ? "text/css" : "image/svg+xml";
            try {
                return answer(200, type, getAssets().open(name));
            } catch (IOException e) {
                return none;
            }
        }

        private long number(Uri uri, String name) {
            try {
                return Long.parseLong(String.valueOf(uri.getQueryParameter(name)));
            } catch (NumberFormatException e) {
                return 0;
            }
        }

        @Override
        public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
            return true; // this page never goes anywhere else
        }

        @Override
        public void onPageFinished(WebView view, String url) {
            tellInsets();
        }
    }

    /** A file that isn't looked for until somebody reads it. */
    private static final class Late extends InputStream {
        interface Maker {
            InputStream make() throws IOException;
        }

        private final Maker maker;
        private InputStream from;

        Late(Maker maker) {
            this.maker = maker;
        }

        private InputStream from() throws IOException {
            if (from == null) {
                from = maker.make();
            }
            return from;
        }

        @Override
        public int read() throws IOException {
            return from().read();
        }

        @Override
        public int read(byte[] data, int at, int length) throws IOException {
            return from().read(data, at, length);
        }

        @Override
        public int available() throws IOException {
            return from == null ? 0 : from.available();
        }

        @Override
        public void close() throws IOException {
            if (from != null) {
                from.close();
            }
        }
    }
}
