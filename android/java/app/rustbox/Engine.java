package app.rustbox;

import java.io.IOException;
import org.json.JSONException;
import org.json.JSONObject;

/** The part written in Rust, the same as on a computer. Its calls block. */
final class Engine {
    static {
        System.loadLibrary("rustbox_phone");
    }

    private Engine() {}

    private static native String call(String what, String ask);

    /** The text of the QR code in a picture in shades of gray, or null. */
    static native String readCode(byte[] gray, int width, int height, int stride);

    /** The message of the exception is for the person. */
    static JSONObject ask(String what, JSONObject ask) throws IOException {
        String answer = call(what, ask.toString());
        if (answer == null || answer.isEmpty()) {
            throw new IOException("internal error");
        }
        if (answer.charAt(0) == '!') {
            throw new IOException(answer.substring(1));
        }
        try {
            return new JSONObject(answer.substring(1));
        } catch (JSONException e) {
            throw new IOException("internal error", e);
        }
    }

    static JSONObject ask(String what, Object... pairs) throws IOException {
        return ask(what, json(pairs));
    }

    /** Names and values, one after the other. */
    static JSONObject json(Object... pairs) {
        JSONObject out = new JSONObject();
        try {
            for (int i = 0; i < pairs.length; i += 2) {
                out.put((String) pairs[i], pairs[i + 1]);
            }
        } catch (JSONException e) {
            throw new IllegalArgumentException(e);
        }
        return out;
    }
}
