package app.rustbox;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ImageFormat;
import android.graphics.Matrix;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RectF;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.media.Image;
import android.media.ImageReader;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.view.Gravity;
import android.view.Surface;
import android.view.TextureView;
import android.view.View;
import android.view.WindowInsets;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.TextView;
import java.nio.ByteBuffer;
import java.util.List;

/** Points the camera at the computer's screen to link this phone. The picture never leaves it. */
public final class ScanActivity extends Activity {
    private static final int WIDTH = 1280;
    private static final int HEIGHT = 720;

    private TextureView preview;
    private TextView hint;
    private HandlerThread thread;
    private Handler work;
    private CameraDevice camera;
    private ImageReader reader;
    private boolean found;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        MainActivity.wholeScreen(getWindow());
        FrameLayout all = new FrameLayout(this);
        preview = new TextureView(this);
        all.addView(preview);
        all.addView(new Frame(this));

        float dp = getResources().getDisplayMetrics().density;
        hint = new TextView(this);
        hint.setText("On your computer, open Rust Box, go to Devices and choose Link another device.");
        hint.setTextColor(Color.WHITE);
        hint.setTextSize(17);
        hint.setGravity(Gravity.CENTER);
        hint.setPadding((int) (32 * dp), 0, (int) (32 * dp), 0);
        FrameLayout.LayoutParams top = new FrameLayout.LayoutParams(-1, -2, Gravity.TOP);
        all.addView(hint, top);
        Button cancel = new Button(this, null, 0, android.R.style.Widget_Material_Button_Borderless);
        cancel.setText("Type the code instead");
        cancel.setAllCaps(false);
        cancel.setTextColor(Color.WHITE);
        cancel.setTextSize(16);
        cancel.setMinHeight((int) (56 * dp));
        cancel.setOnClickListener(v -> finish());
        FrameLayout.LayoutParams bottom = new FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM);
        all.addView(cancel, bottom);
        all.setOnApplyWindowInsetsListener((v, insets) -> {
            top.topMargin = insets.getSystemWindowInsetTop() + (int) (56 * dp);
            bottom.bottomMargin = insets.getSystemWindowInsetBottom() + (int) (24 * dp);
            all.requestLayout();
            return insets;
        });
        setContentView(all);
        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[] {Manifest.permission.CAMERA}, 1);
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] names, int[] results) {
        if (results.length == 0 || results[0] != PackageManager.PERMISSION_GRANTED) {
            finish(); // the code can also be typed
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        thread = new HandlerThread("camera");
        thread.start();
        work = new Handler(thread.getLooper());
        if (preview.isAvailable()) {
            start();
        }
        preview.setSurfaceTextureListener(new TextureView.SurfaceTextureListener() {
            @Override
            public void onSurfaceTextureAvailable(SurfaceTexture texture, int width, int height) {
                start();
            }

            @Override
            public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int width, int height) {
                fit();
            }

            @Override
            public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) {
                return true;
            }

            @Override
            public void onSurfaceTextureUpdated(SurfaceTexture texture) {}
        });
    }

    @Override
    protected void onPause() {
        super.onPause();
        if (camera != null) {
            camera.close();
            camera = null;
        }
        if (reader != null) {
            reader.close();
            reader = null;
        }
        thread.quitSafely();
    }

    /** Fills the screen without stretching the picture. */
    private void fit() {
        float w = preview.getWidth(), h = preview.getHeight();
        float shown = h * HEIGHT / WIDTH;
        Matrix m = new Matrix();
        m.setScale(Math.max(1, shown / w), Math.max(1, w / shown), w / 2, h / 2);
        preview.setTransform(m);
    }

    private void start() {
        if (camera != null || checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            return;
        }
        fit();
        CameraManager cameras = getSystemService(CameraManager.class);
        try {
            String chosen = null;
            for (String id : cameras.getCameraIdList()) {
                Integer facing = cameras.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING);
                if (chosen == null || (facing != null && facing == CameraCharacteristics.LENS_FACING_BACK)) {
                    chosen = id;
                    if (facing != null && facing == CameraCharacteristics.LENS_FACING_BACK) {
                        break;
                    }
                }
            }
            if (chosen == null) {
                hint.setText("This phone's camera can't be used. Type the code instead.");
                return;
            }
            cameras.openCamera(chosen, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice opened) {
                    camera = opened;
                    show();
                }

                @Override
                public void onDisconnected(CameraDevice opened) {
                    opened.close();
                }

                @Override
                public void onError(CameraDevice opened, int error) {
                    opened.close();
                    hint.setText("The camera can't be used right now. Type the code instead.");
                }
            }, App.MAIN);
        } catch (CameraAccessException | SecurityException | IllegalArgumentException e) {
            hint.setText("The camera can't be used right now. Type the code instead.");
        }
    }

    private void show() {
        SurfaceTexture texture = preview.getSurfaceTexture();
        if (camera == null || texture == null) {
            return;
        }
        texture.setDefaultBufferSize(WIDTH, HEIGHT);
        Surface screen = new Surface(texture);
        reader = ImageReader.newInstance(WIDTH, HEIGHT, ImageFormat.YUV_420_888, 2);
        reader.setOnImageAvailableListener(this::look, work);
        try {
            CaptureRequest.Builder request = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            request.addTarget(screen);
            request.addTarget(reader.getSurface());
            request.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
            camera.createCaptureSession(List.of(screen, reader.getSurface()), new CameraCaptureSession.StateCallback() {
                @Override
                public void onConfigured(CameraCaptureSession session) {
                    try {
                        session.setRepeatingRequest(request.build(), null, work);
                    } catch (CameraAccessException | IllegalStateException e) {
                        // It was closed in the meantime.
                    }
                }

                @Override
                public void onConfigureFailed(CameraCaptureSession session) {
                    hint.setText("The camera can't be used right now. Type the code instead.");
                }
            }, App.MAIN);
        } catch (CameraAccessException | IllegalStateException e) {
            hint.setText("The camera can't be used right now. Type the code instead.");
        }
    }

    private void look(ImageReader from) {
        try (Image image = from.acquireLatestImage()) {
            if (image == null || found) {
                return;
            }
            Image.Plane gray = image.getPlanes()[0];
            ByteBuffer buffer = gray.getBuffer();
            byte[] data = new byte[buffer.remaining()];
            buffer.get(data);
            String text = Engine.readCode(data, image.getWidth(), image.getHeight(), gray.getRowStride());
            if (text == null) {
                return;
            }
            if (!text.trim().toUpperCase().startsWith("RUST")) {
                runOnUiThread(() -> hint.setText("That isn't a Rust Box link code. On your computer, go to Devices and choose Link another device."));
                return;
            }
            found = true;
            setResult(RESULT_OK, new Intent().putExtra("code", text));
            finish();
        } catch (IllegalStateException e) {
            // It was closed in the meantime.
        }
    }

    /** Darkens everything but where the code goes. */
    private static final class Frame extends View {
        private final Paint veil = new Paint();
        private final Paint edge = new Paint(Paint.ANTI_ALIAS_FLAG);

        Frame(Context c) {
            super(c);
            float dp = getResources().getDisplayMetrics().density;
            veil.setColor(0xa0000000);
            edge.setColor(0xfff0803c);
            edge.setStyle(Paint.Style.STROKE);
            edge.setStrokeWidth(4 * dp);
        }

        @Override
        protected void onDraw(Canvas canvas) {
            float w = getWidth(), h = getHeight(), side = Math.min(w, h) * 0.76f, round = side * 0.08f;
            RectF hole = new RectF((w - side) / 2, (h - side) / 2, (w + side) / 2, (h + side) / 2);
            Path around = new Path();
            around.setFillType(Path.FillType.EVEN_ODD);
            around.addRect(0, 0, w, h, Path.Direction.CW);
            around.addRoundRect(hole, round, round, Path.Direction.CW);
            canvas.drawPath(around, veil);
            canvas.drawRoundRect(hole, round, round, edge);
        }
    }
}
