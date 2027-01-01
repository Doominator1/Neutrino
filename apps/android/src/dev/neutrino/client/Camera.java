package dev.neutrino.client;

import android.annotation.SuppressLint;
import android.content.Context;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaFormat;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLExt;
import android.opengl.EGLSurface;
import android.opengl.GLES11Ext;
import android.opengl.GLES20;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import android.view.Display;
import android.view.Surface;
import android.view.WindowManager;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.FloatBuffer;
import java.util.Collections;
import java.util.concurrent.CountDownLatch;

/**
 * Sends this device's front camera while it lives, as 720p30 H.264: the
 * camera's pictures are drawn upright, whichever way the device is held,
 * onto the encoder's input. Everything runs on its own thread.
 */
final class Camera {
    private static final int W = 1280, H = 720, FPS = 30, BITRATE = 3_000_000, KEYFRAME_SECS = 5;

    private static final String VERTEX =
            "attribute vec2 at; attribute vec2 from; varying vec2 uv;"
            + "void main() { gl_Position = vec4(at, 0.0, 1.0); uv = from; }";
    private static final String FRAGMENT =
            "#extension GL_OES_EGL_image_external : require\n"
            + "precision mediump float; uniform samplerExternalOES picture; varying vec2 uv;"
            + "void main() { gl_FragColor = texture2D(picture, uv); }";
    /** The output's corners, as a triangle strip. */
    private static final float[] CORNERS = {-1, 1, 1, 1, -1, -1, 1, -1};

    private final long handle;
    private final Runnable failed;
    private final CameraManager cameras;
    private final Display display;
    private final HandlerThread thread = new HandlerThread("camera");
    private final Handler handler;
    private boolean stopped;

    private CameraDevice device;
    private boolean front;
    private int sensorDegrees;
    private MediaCodec encoder;
    private byte[] parameterSets = {};
    /** Frames are held back until a keyframe after one couldn't be sent. */
    private boolean needKeyframe = true;

    private EGLDisplay egl = EGL14.EGL_NO_DISPLAY;
    private EGLContext context = EGL14.EGL_NO_CONTEXT;
    private EGLSurface target = EGL14.EGL_NO_SURFACE;
    private SurfaceTexture picture;
    private Surface pictureSurface, encoderSurface;
    private final FloatBuffer corners = floats(CORNERS), from = floats(new float[8]);

    /** `failed` is called, on any thread, if it can't be used. */
    Camera(Context c, long handle, Runnable failed) {
        this.handle = handle;
        this.failed = failed;
        cameras = c.getSystemService(CameraManager.class);
        display = c.getSystemService(WindowManager.class).getDefaultDisplay();
        thread.start();
        handler = new Handler(thread.getLooper());
        handler.post(() -> {
            try {
                startEncoder();
                startDrawing();
                openCamera();
            } catch (IOException | CameraAccessException | RuntimeException e) {
                fail(e.toString());
                release();
            }
        });
    }

    /** Nothing is sent once this returns (before disconnecting). */
    void stop() {
        CountDownLatch done = new CountDownLatch(1);
        handler.post(() -> {
            release();
            done.countDown();
        });
        try {
            done.await();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        thread.quitSafely();
    }

    private void fail(String why) {
        Log.w("Neutrino", "camera: " + why);
        if (!stopped) failed.run();
    }

    private void release() {
        if (stopped) return;
        stopped = true;
        if (device != null) device.close();
        if (encoder != null) encoder.release();
        if (picture != null) picture.release();
        if (pictureSurface != null) pictureSurface.release();
        if (egl != EGL14.EGL_NO_DISPLAY) {
            EGL14.eglMakeCurrent(egl, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT);
            if (target != EGL14.EGL_NO_SURFACE) EGL14.eglDestroySurface(egl, target);
            if (context != EGL14.EGL_NO_CONTEXT) EGL14.eglDestroyContext(egl, context);
        }
        if (encoderSurface != null) encoderSurface.release();
    }

    // ---- the camera

    @SuppressLint("MissingPermission")
    private void openCamera() throws CameraAccessException {
        String id = null;
        for (String c : cameras.getCameraIdList()) {
            Integer facing = cameras.getCameraCharacteristics(c).get(CameraCharacteristics.LENS_FACING);
            boolean isFront = facing != null && facing == CameraCharacteristics.LENS_FACING_FRONT;
            if (id == null || isFront) {
                id = c;
                front = isFront;
            }
            if (isFront) break;
        }
        if (id == null) throw new IllegalStateException("none here");
        Integer degrees = cameras.getCameraCharacteristics(id).get(CameraCharacteristics.SENSOR_ORIENTATION);
        sensorDegrees = degrees == null ? 0 : degrees;
        cameras.openCamera(id, new CameraDevice.StateCallback() {
            @Override
            public void onOpened(CameraDevice d) {
                if (stopped) {
                    d.close();
                    return;
                }
                device = d;
                capture(d);
            }

            // Another app took it, or it failed.
            @Override public void onDisconnected(CameraDevice d) {
                fail("taken by another app");
                d.close();
            }

            @Override public void onError(CameraDevice d, int error) {
                fail("error " + error);
                d.close();
            }
        }, handler);
    }

    private void capture(CameraDevice d) {
        try {
            CaptureRequest.Builder r = d.createCaptureRequest(CameraDevice.TEMPLATE_RECORD);
            r.addTarget(pictureSurface);
            d.createCaptureSession(Collections.singletonList(pictureSurface), new CameraCaptureSession.StateCallback() {
                @Override
                public void onConfigured(CameraCaptureSession s) {
                    if (stopped) return;
                    try {
                        s.setRepeatingRequest(r.build(), null, handler);
                    } catch (CameraAccessException | IllegalStateException e) {
                        fail(e.toString());
                    }
                }

                @Override public void onConfigureFailed(CameraCaptureSession s) {
                    fail("can't capture " + W + "x" + H);
                }
            }, handler);
        } catch (CameraAccessException | IllegalStateException e) {
            fail(e.toString());
        }
    }

    // ---- drawing its pictures onto the encoder's input

    private void startDrawing() {
        egl = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
        int[] version = new int[2];
        EGL14.eglInitialize(egl, version, 0, version, 1);
        int[] want = {EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8,
                EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT, EGLExt.EGL_RECORDABLE_ANDROID, 1, EGL14.EGL_NONE};
        EGLConfig[] config = new EGLConfig[1];
        int[] count = new int[1];
        if (!EGL14.eglChooseConfig(egl, want, 0, config, 0, 1, count, 0) || count[0] == 0) {
            throw new IllegalStateException("no EGL config for the encoder");
        }
        context = EGL14.eglCreateContext(egl, config[0], EGL14.EGL_NO_CONTEXT,
                new int[] {EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE}, 0);
        target = EGL14.eglCreateWindowSurface(egl, config[0], encoderSurface, new int[] {EGL14.EGL_NONE}, 0);
        if (!EGL14.eglMakeCurrent(egl, target, target, context)) throw new IllegalStateException("eglMakeCurrent");

        int program = GLES20.glCreateProgram();
        GLES20.glAttachShader(program, shader(GLES20.GL_VERTEX_SHADER, VERTEX));
        GLES20.glAttachShader(program, shader(GLES20.GL_FRAGMENT_SHADER, FRAGMENT));
        GLES20.glLinkProgram(program);
        GLES20.glUseProgram(program);
        GLES20.glViewport(0, 0, W, H);
        int at = GLES20.glGetAttribLocation(program, "at"), uv = GLES20.glGetAttribLocation(program, "from");
        GLES20.glVertexAttribPointer(at, 2, GLES20.GL_FLOAT, false, 0, corners);
        GLES20.glVertexAttribPointer(uv, 2, GLES20.GL_FLOAT, false, 0, from);
        GLES20.glEnableVertexAttribArray(at);
        GLES20.glEnableVertexAttribArray(uv);

        int[] texture = new int[1];
        GLES20.glGenTextures(1, texture, 0);
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, texture[0]);
        for (int p : new int[] {GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_TEXTURE_MAG_FILTER}) {
            GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, p, GLES20.GL_LINEAR);
        }
        for (int p : new int[] {GLES20.GL_TEXTURE_WRAP_S, GLES20.GL_TEXTURE_WRAP_T}) {
            GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, p, GLES20.GL_CLAMP_TO_EDGE);
        }
        picture = new SurfaceTexture(texture[0]);
        picture.setDefaultBufferSize(W, H);
        picture.setOnFrameAvailableListener(t -> draw(), handler);
        pictureSurface = new Surface(picture);
    }

    private static int shader(int type, String source) {
        int s = GLES20.glCreateShader(type);
        GLES20.glShaderSource(s, source);
        GLES20.glCompileShader(s);
        return s;
    }

    private void draw() {
        if (stopped) return;
        picture.updateTexImage();
        // Still sending earlier ones: skip this one before it's encoded.
        if (!Native.cameraReady(handle)) return;
        turnUpright();
        GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4);
        EGLExt.eglPresentationTimeANDROID(egl, target, picture.getTimestamp());
        EGL14.eglSwapBuffers(egl, target);
    }

    /**
     * Where in the camera's picture each output corner comes from. The
     * picture is as the sensor sees it: turned by how the sensor is mounted
     * and how the device is held. On its side it's cropped to the output's
     * shape.
     */
    private void turnUpright() {
        int held = display.getRotation() * 90;
        int turn = (front ? sensorDegrees + held : sensorDegrees - held + 360) % 360;
        double cos = Math.cos(Math.toRadians(turn)), sin = Math.sin(Math.toRadians(turn));
        float crop = turn % 180 == 0 ? 1 : (float) (H * H) / (W * W);
        for (int i = 0; i < 4; i++) {
            // From the centre, right and down.
            double x = CORNERS[2 * i] / 2, y = -CORNERS[2 * i + 1] / 2 * crop;
            from.put(2 * i, (float) (0.5 + x * cos + y * sin));
            from.put(2 * i + 1, (float) (0.5 - x * sin + y * cos));
        }
    }

    private static FloatBuffer floats(float[] v) {
        FloatBuffer b = ByteBuffer.allocateDirect(v.length * 4).order(ByteOrder.nativeOrder()).asFloatBuffer();
        b.put(v).position(0);
        return b;
    }

    // ---- the encoder

    private void startEncoder() throws IOException {
        MediaFormat f = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, W, H);
        f.setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
        f.setInteger(MediaFormat.KEY_BIT_RATE, BITRATE);
        f.setInteger(MediaFormat.KEY_FRAME_RATE, FPS);
        f.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, KEYFRAME_SECS);
        f.setInteger(MediaFormat.KEY_PRIORITY, 0);
        f.setInteger(MediaFormat.KEY_LATENCY, 1);
        f.setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709);
        f.setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED);
        f.setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO);
        encoder = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC);
        encoder.setCallback(new MediaCodec.Callback() {
            @Override public void onInputBufferAvailable(MediaCodec c, int i) {}
            @Override public void onOutputFormatChanged(MediaCodec c, MediaFormat f) {}
            @Override public void onError(MediaCodec c, MediaCodec.CodecException e) { fail("encoder: " + e); }
            @Override public void onOutputBufferAvailable(MediaCodec c, int i, MediaCodec.BufferInfo info) {
                if (!stopped) send(c, i, info);
            }
        }, handler);
        encoder.configure(f, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
        encoderSurface = encoder.createInputSurface();
        encoder.start();
    }

    private void send(MediaCodec c, int i, MediaCodec.BufferInfo info) {
        boolean sets = (info.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0;
        boolean key = (info.flags & MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0;
        int before = key && !sets ? parameterSets.length : 0;
        byte[] data = new byte[before + info.size];
        System.arraycopy(parameterSets, 0, data, 0, before);
        ByteBuffer b = c.getOutputBuffer(i);
        b.position(info.offset);
        b.get(data, before, info.size);
        c.releaseOutputBuffer(i, false);
        if (sets) {
            parameterSets = data;
            return;
        }
        if (needKeyframe && !key) return;
        needKeyframe = !Native.sendCamera(handle, data);
        if (needKeyframe) {
            Bundle ask = new Bundle();
            ask.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0);
            c.setParameters(ask);
        }
    }
}
