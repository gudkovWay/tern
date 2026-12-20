package so.stencil.platform;

import android.accessibilityservice.AccessibilityService;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.ColorSpace;
import android.hardware.HardwareBuffer;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.text.TextUtils;
import android.util.Log;
import android.view.Display;
import android.view.accessibility.AccessibilityEvent;
import java.io.File;
import java.io.FileOutputStream;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Minimal, on-demand screen capture helper backed by Android 11+ (API 30)
 * {@link AccessibilityService#takeScreenshot}.
 *
 * Privacy & security invariants:
 * - Declares {@code canRetrieveWindowContent="false"} and listens to zero
 *   accessibility events; never inspects UI trees, text fields, or keystrokes.
 * - Captures ONLY when explicitly triggered by the user from the floating
 *   assistant overlay, and fails closed whenever the host app is locked.
 * - Respects Android {@code FLAG_SECURE} windows automatically at the OS layer.
 */
public final class ScreenCaptureService extends AccessibilityService {
    private static final String TAG = "stencil";
    private static final int MAX_DIM_PX = 1280;
    private static final int JPEG_QUALITY = 82;
    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final ExecutorService WORKER = Executors.newSingleThreadExecutor();

    private static volatile ScreenCaptureService instance;

    public interface Callback {
        void onCaptured(String path, String error);
    }

    @Override
    public void onCreate() {
        super.onCreate();
        Log.i(TAG, "ScreenCaptureService created");
    }

    @Override
    protected void onServiceConnected() {
        super.onServiceConnected();
        instance = this;
        Log.i(TAG, "ScreenCaptureService connected");
        FloatingAssistantService.onScreenCaptureAvailabilityChanged();
    }

    @Override
    public void onAccessibilityEvent(AccessibilityEvent event) {
        // Intentionally unused: this service performs on-demand screenshot capture only.
    }

    @Override
    public void onInterrupt() {
        // No continuous state to interrupt.
    }

    @Override
    public boolean onUnbind(Intent intent) {
        if (instance == this) {
            instance = null;
        }
        Log.i(TAG, "ScreenCaptureService unbound");
        FloatingAssistantService.onScreenCaptureAvailabilityChanged();
        return super.onUnbind(intent);
    }

    @Override
    public void onDestroy() {
        if (instance == this) {
            instance = null;
        }
        Log.i(TAG, "ScreenCaptureService destroyed");
        FloatingAssistantService.onScreenCaptureAvailabilityChanged();
        super.onDestroy();
    }

    /** True when the user has enabled this service and Android 11+ capture is supported. */
    public static boolean isAvailable() {
        return Build.VERSION.SDK_INT >= 30 && instance != null;
    }

    /** Opens Android's Accessibility Settings so the user can opt in once. */
    public static void openSettings(Context context) {
        if (context == null) {
            return;
        }
        Intent i = new Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS);
        i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        try {
            context.startActivity(i);
        } catch (Exception e) {
            Log.w(TAG, "failed to open accessibility settings", e);
        }
    }

    /** Checks whether the service is enabled in system secure settings (even if detached). */
    public static boolean isEnabledInSettings(Context context) {
        if (context == null) {
            return false;
        }
        try {
            String enabled = Settings.Secure.getString(
                    context.getContentResolver(), Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES);
            if (TextUtils.isEmpty(enabled)) {
                return false;
            }
            ComponentName cn = new ComponentName(context, ScreenCaptureService.class);
            String full = cn.flattenToString();
            String shortName = cn.flattenToShortString();
            for (String raw : enabled.split(":")) {
                String item = raw.trim();
                if (item.isEmpty()) {
                    continue;
                }
                if (full.equalsIgnoreCase(item) || shortName.equalsIgnoreCase(item)) {
                    return true;
                }
                ComponentName parsed = ComponentName.unflattenFromString(item);
                if (cn.equals(parsed)) {
                    return true;
                }
            }
        } catch (Throwable ignored) {
        }
        return false;
    }

    /**
     * Captures the default display into a temporary scaled JPEG inside
     * {@code cacheDir/overlay_share/}. Always invokes {@code callback} on the
     * main thread, with a bounded timeout so the overlay never hangs.
     */
    public static void captureScreen(Context context, Callback callback) {
        if (callback == null) {
            return;
        }
        if (context == null) {
            MAIN.post(() -> callback.onCaptured(null, "Ошибка контекста"));
            return;
        }
        if (FloatingAssistantService.isLocked()) {
            MAIN.post(() -> callback.onCaptured(null, "Приложение заблокировано"));
            return;
        }
        if (Build.VERSION.SDK_INT < 30) {
            MAIN.post(() -> callback.onCaptured(null, "Требуется Android 11+"));
            return;
        }
        final ScreenCaptureService svc = instance;
        if (svc == null) {
            MAIN.post(() -> callback.onCaptured(null, "not_enabled"));
            return;
        }
        final Context appContext = context.getApplicationContext() != null
                ? context.getApplicationContext()
                : context;

        final AtomicBoolean done = new AtomicBoolean(false);
        final Runnable timeout = () -> {
            if (done.compareAndSet(false, true)) {
                callback.onCaptured(null, "Таймаут снимка экрана");
            }
        };
        MAIN.postDelayed(timeout, 900L);

        try {
            svc.takeScreenshot(
                    Display.DEFAULT_DISPLAY,
                    WORKER,
                    new AccessibilityService.TakeScreenshotCallback() {
                        @Override
                        public void onSuccess(AccessibilityService.ScreenshotResult result) {
                            String savedPath = null;
                            String err = null;
                            HardwareBuffer buf = null;
                            Bitmap hw = null;
                            Bitmap sw = null;
                            Bitmap scaled = null;
                            try {
                                if (FloatingAssistantService.isLocked()) {
                                    err = "Приложение заблокировано";
                                } else if (result == null) {
                                    err = "Пустой буфер экрана";
                                } else {
                                    buf = result.getHardwareBuffer();
                                    ColorSpace cs = result.getColorSpace();
                                    if (buf == null) {
                                        err = "Пустой буфер экрана";
                                    } else {
                                        hw = Bitmap.wrapHardwareBuffer(buf, cs);
                                        if (hw == null) {
                                            err = "Не удалось прочитать экран";
                                        } else {
                                            sw = hw.copy(Bitmap.Config.ARGB_8888, false);
                                            if (sw == null) {
                                                err = "Экран защищён от снимка";
                                            } else {
                                                Bitmap outBmp = sw;
                                                int w = sw.getWidth();
                                                int h = sw.getHeight();
                                                int maxDim = Math.max(w, h);
                                                if (maxDim > MAX_DIM_PX && w > 0 && h > 0) {
                                                    float scale = (float) MAX_DIM_PX / maxDim;
                                                    int nw = Math.max(1, Math.round(w * scale));
                                                    int nh = Math.max(1, Math.round(h * scale));
                                                    scaled = Bitmap.createScaledBitmap(sw, nw, nh, true);
                                                    outBmp = scaled;
                                                }
                                                File dir = new File(appContext.getCacheDir(), "overlay_share");
                                                if (!dir.exists()) {
                                                    //noinspection ResultOfMethodCallIgnored
                                                    dir.mkdirs();
                                                }
                                                File file = new File(dir, "screen_" + System.currentTimeMillis() + ".jpg");
                                                try (FileOutputStream fos = new FileOutputStream(file)) {
                                                    if (outBmp.compress(Bitmap.CompressFormat.JPEG, JPEG_QUALITY, fos)) {
                                                        savedPath = file.getAbsolutePath();
                                                    } else {
                                                        err = "Ошибка кодирования JPEG";
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } catch (Throwable t) {
                                Log.w(TAG, "screen capture processing failed", t);
                                err = "Не удалось сохранить снимок";
                            } finally {
                                if (scaled != null && scaled != sw) {
                                    scaled.recycle();
                                }
                                if (sw != null) {
                                    sw.recycle();
                                }
                                if (hw != null) {
                                    hw.recycle();
                                }
                                if (buf != null) {
                                    try {
                                        buf.close();
                                    } catch (Throwable ignored) {
                                    }
                                }
                            }
                            final String finalPath = savedPath;
                            final String finalErr = err;
                            MAIN.post(() -> {
                                MAIN.removeCallbacks(timeout);
                                if (done.compareAndSet(false, true)) {
                                    callback.onCaptured(finalPath, finalErr);
                                } else if (finalPath != null) {
                                    // Timed out before completion: remove orphan temp file.
                                    //noinspection ResultOfMethodCallIgnored
                                    new File(finalPath).delete();
                                }
                            });
                        }

                        @Override
                        public void onFailure(int errorCode) {
                            Log.w(TAG, "takeScreenshot failed: errorCode=" + errorCode);
                            final String msg;
                            if (errorCode == AccessibilityService.ERROR_TAKE_SCREENSHOT_INTERVAL_TIME_SHORT) {
                                msg = "rate_limited";
                            } else if (errorCode == AccessibilityService.ERROR_TAKE_SCREENSHOT_NO_ACCESSIBILITY_ACCESS) {
                                if (instance == svc) {
                                    instance = null;
                                    FloatingAssistantService.onScreenCaptureAvailabilityChanged();
                                }
                                msg = "not_enabled";
                            } else {
                                msg = "Снимок экрана недоступен (" + errorCode + ")";
                            }
                            MAIN.post(() -> {
                                MAIN.removeCallbacks(timeout);
                                if (done.compareAndSet(false, true)) {
                                    callback.onCaptured(null, msg);
                                }
                            });
                        }
                    });
        } catch (Throwable t) {
            Log.w(TAG, "takeScreenshot threw", t);
            MAIN.removeCallbacks(timeout);
            if (done.compareAndSet(false, true)) {
                MAIN.post(() -> callback.onCaptured(null, "Ошибка захвата экрана"));
            }
        }
    }
}
