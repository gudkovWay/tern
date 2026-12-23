package so.stencil.platform;

import android.accessibilityservice.AccessibilityService;
import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.Activity;
import android.app.KeyguardManager;
import android.content.BroadcastReceiver;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.ColorSpace;
import android.hardware.HardwareBuffer;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Parcel;
import android.os.Process;
import android.os.ResultReceiver;
import android.os.SystemClock;
import android.provider.Settings;
import android.text.TextUtils;
import android.util.Log;
import android.view.Display;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityManager;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Minimal, on-demand screen capture helper backed by Android 11+ (API 30)
 * {@link AccessibilityService#takeScreenshot}.
 *
 * Runs in an isolated lightweight {@code :capture} process so swiping the host
 * UI task away from Recents does not kill the bound AccessibilityService.
 * Communicates with the main UI process via internal same-package broadcasts
 * ({@code RECEIVER_NOT_EXPORTED}) and a parcelled {@link ResultReceiver}.
 *
 * Privacy & security invariants:
 * - Declares {@code canRetrieveWindowContent="false"} and listens to zero
 *   accessibility events; never inspects UI trees, text fields, or keystrokes.
 * - Captures ONLY when explicitly triggered by the user from the floating
 *   assistant overlay, and fails closed whenever the host app or device
 *   keyguard is locked.
 * - Respects Android {@code FLAG_SECURE} windows automatically at the OS layer.
 */
public final class ScreenCaptureService extends AccessibilityService {
    private static final String TAG = "stencil";
    private static final int MAX_DIM_PX = 1280;
    private static final int JPEG_QUALITY = 82;
    private static final long LOCAL_TIMEOUT_MS = 1000L;
    private static final long IPC_TIMEOUT_MS = 1200L;
    private static final long RECOVERY_TOGGLE_DELAY_MS = 200L;
    private static final long RECOVERY_POLL_STEP_MS = 100L;
    private static final long RECOVERY_POLL_MAX_MS = 1000L;
    private static final long RECOVERY_COOLDOWN_MS = 8000L;

    static final String ACTION_CAPTURE = "so.stencil.platform.capture.ACTION_CAPTURE";
    static final String ACTION_PING = "so.stencil.platform.capture.ACTION_PING";
    static final String ACTION_STATE_CHANGED = "so.stencil.platform.capture.ACTION_STATE_CHANGED";

    private static final String EXTRA_RECEIVER = "receiver";
    private static final String EXTRA_PATH = "extra_path";
    private static final String EXTRA_ERROR = "extra_error";
    private static final String EXTRA_PID = "extra_pid";
    private static final String SHARE_DIR_NAME = "overlay_share";
    private static final String PID_FILE_NAME = ".capture_pid";

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final ExecutorService WORKER = Executors.newSingleThreadExecutor();
    private static final AtomicBoolean RECOVERING = new AtomicBoolean(false);
    private static volatile long lastRecoveryElapsedMs;

    private static volatile ScreenCaptureService instance;
    private BroadcastReceiver ipcReceiver;

    public interface Callback {
        void onCaptured(String path, String error);
    }

    @Override
    public void onCreate() {
        super.onCreate();
        Log.i(TAG, "ScreenCaptureService created (pid=" + Process.myPid() + ")");
    }

    @Override
    protected void onServiceConnected() {
        super.onServiceConnected();
        instance = this;
        registerIpcReceiver();
        writePidMarker(this);
        Log.i(TAG, "ScreenCaptureService connected (pid=" + Process.myPid() + ")");
        notifyStateChanged(this);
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
        Log.i(TAG, "ScreenCaptureService unbound (pid=" + Process.myPid() + ")");
        cleanupConnection();
        return super.onUnbind(intent);
    }

    @Override
    public void onDestroy() {
        Log.i(TAG, "ScreenCaptureService destroyed (pid=" + Process.myPid() + ")");
        cleanupConnection();
        super.onDestroy();
    }

    private void cleanupConnection() {
        if (instance == this) {
            instance = null;
        }
        unregisterIpcReceiver();
        deletePidMarkerIfMine(this);
        notifyStateChanged(this);
    }

    private void registerIpcReceiver() {
        if (ipcReceiver != null) {
            return;
        }
        ipcReceiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                if (intent == null) {
                    return;
                }
                String action = intent.getAction();
                if (ACTION_PING.equals(action)) {
                    handlePingBroadcast(intent);
                } else if (ACTION_CAPTURE.equals(action)) {
                    handleCaptureBroadcast(intent);
                }
            }
        };
        IntentFilter filter = new IntentFilter();
        filter.addAction(ACTION_CAPTURE);
        filter.addAction(ACTION_PING);
        if (Build.VERSION.SDK_INT >= 33) {
            registerReceiver(ipcReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(ipcReceiver, filter);
        }
    }

    private void unregisterIpcReceiver() {
        if (ipcReceiver != null) {
            try {
                unregisterReceiver(ipcReceiver);
            } catch (Throwable ignored) {
            }
            ipcReceiver = null;
        }
    }

    private void handlePingBroadcast(Intent intent) {
        ResultReceiver rr = getResultReceiverExtra(intent);
        if (instance != this) {
            if (rr != null) {
                rr.send(Activity.RESULT_CANCELED, null);
            }
            return;
        }
        File marker = pidFile(this);
        boolean existed = marker.isFile();
        writePidMarker(this);
        if (!existed) {
            notifyStateChanged(this);
        }
        if (rr != null) {
            Bundle data = new Bundle();
            data.putInt(EXTRA_PID, Process.myPid());
            rr.send(Activity.RESULT_OK, data);
        }
    }

    private void handleCaptureBroadcast(Intent intent) {
        ResultReceiver rr = getResultReceiverExtra(intent);
        if (rr == null) {
            return;
        }
        if (instance != this) {
            sendCaptureResult(rr, null, "not_enabled");
            return;
        }
        if (isDeviceLocked(this)) {
            sendCaptureResult(rr, null, "Экран заблокирован");
            return;
        }
        if (Build.VERSION.SDK_INT < 30) {
            sendCaptureResult(rr, null, "Требуется Android 11+");
            return;
        }
        Context appContext = getApplicationContext() != null ? getApplicationContext() : this;
        performCapture(this, appContext, false, (path, err) -> sendCaptureResult(rr, path, err));
    }

    /** Sends an internal lightweight ping so a live :capture process can refresh its marker if needed. */
    static void ping(Context context) {
        if (context == null || Build.VERSION.SDK_INT < 30) {
            return;
        }
        try {
            Context app = context.getApplicationContext() != null ? context.getApplicationContext() : context;
            Intent intent = new Intent(ACTION_PING);
            intent.setPackage(app.getPackageName());
            app.sendBroadcast(intent);
        } catch (Throwable ignored) {
        }
    }

    /**
     * True when Android 11+ capture is supported and the service is actively
     * connected either in-process or in the live {@code :capture} process.
     *
     * Queries {@link AccessibilityManager#getEnabledAccessibilityServiceList}
     * first because Android populates it from {@code mBoundServices} (excluding
     * {@code mCrashedServices}) and it does not depend on cache files surviving
     * OEM cleaners. Falls back to the durable PID marker if the manager cannot
     * be queried.
     */
    public static boolean isAvailable(Context context) {
        if (Build.VERSION.SDK_INT < 30) {
            return false;
        }
        if (instance != null) {
            return true;
        }
        if (context == null) {
            return false;
        }
        Boolean bound = isBoundInAccessibilityManager(context);
        if (bound != null) {
            return bound;
        }
        return isPidMarkerLive(context);
    }

    /**
     * Returns {@code Boolean.TRUE} when {@link ScreenCaptureService} is actively
     * bound in {@link AccessibilityManager}, {@code Boolean.FALSE} when the
     * manager answered without it (disabled or in {@code mCrashedServices}), or
     * {@code null} if the manager could not be queried.
     */
    private static Boolean isBoundInAccessibilityManager(Context context) {
        try {
            Context app = context.getApplicationContext() != null ? context.getApplicationContext() : context;
            AccessibilityManager am =
                    (AccessibilityManager) app.getSystemService(Context.ACCESSIBILITY_SERVICE);
            if (am == null) {
                return null;
            }
            List<AccessibilityServiceInfo> list =
                    am.getEnabledAccessibilityServiceList(AccessibilityServiceInfo.FEEDBACK_ALL_MASK);
            if (list == null) {
                return null;
            }
            ComponentName target = new ComponentName(app, ScreenCaptureService.class);
            for (AccessibilityServiceInfo info : list) {
                if (info == null) {
                    continue;
                }
                String id = info.getId();
                if (!TextUtils.isEmpty(id)) {
                    ComponentName parsed = ComponentName.unflattenFromString(id);
                    if (target.equals(parsed)) {
                        return Boolean.TRUE;
                    }
                }
                if (info.getResolveInfo() != null && info.getResolveInfo().serviceInfo != null) {
                    String pkg = info.getResolveInfo().serviceInfo.packageName;
                    String cls = info.getResolveInfo().serviceInfo.name;
                    if (target.getPackageName().equals(pkg) && target.getClassName().equals(cls)) {
                        return Boolean.TRUE;
                    }
                }
            }
            return Boolean.FALSE;
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static boolean isPidMarkerLive(Context context) {
        File marker = pidFile(context);
        if (!marker.isFile()) {
            return false;
        }
        String raw = readSmallFile(marker, 64);
        if (TextUtils.isEmpty(raw)) {
            return false;
        }
        int pid;
        try {
            pid = Integer.parseInt(raw.trim());
        } catch (NumberFormatException e) {
            return false;
        }
        if (pid <= 0) {
            return false;
        }
        String cmdline = readSmallFile(new File("/proc/" + pid + "/cmdline"), 256);
        if (TextUtils.isEmpty(cmdline)) {
            return false;
        }
        int nul = cmdline.indexOf('\0');
        String procName = nul >= 0 ? cmdline.substring(0, nul) : cmdline.trim();
        String expected = context.getPackageName() + ":capture";
        return procName.startsWith(expected);
    }

    /**
     * True when the service is opted-in in Accessibility Settings, currently
     * detached/crashed (e.g. after HyperOS {@code SwipeUpClean}), and this app
     * holds {@code WRITE_SECURE_SETTINGS} to rebind it without manual toggling.
     */
    static boolean canAutoRecover(Context context) {
        if (context == null || Build.VERSION.SDK_INT < 30) {
            return false;
        }
        Context app = context.getApplicationContext() != null ? context.getApplicationContext() : context;
        if (isAvailable(app) || !isEnabledInSettings(app)) {
            return false;
        }
        return app.checkSelfPermission(android.Manifest.permission.WRITE_SECURE_SETTINGS)
                == PackageManager.PERMISSION_GRANTED;
    }

    /**
     * Attempts a single rate-limited Settings.Secure off/on toggle for
     * {@link ScreenCaptureService} alone (preserving every other enabled
     * accessibility service) so Android's {@code AccessibilityManagerService}
     * clears {@code mCrashedServices} and rebinds {@code :capture}.
     * Always invokes {@code onFinished} on the main thread when provided.
     */
    static void recoverIfDetached(Context context, Runnable onFinished) {
        if (context == null) {
            if (onFinished != null) {
                MAIN.post(onFinished);
            }
            return;
        }
        final Context app = context.getApplicationContext() != null ? context.getApplicationContext() : context;
        if (!canAutoRecover(app)) {
            if (onFinished != null) {
                MAIN.post(onFinished);
            }
            return;
        }
        long now = SystemClock.elapsedRealtime();
        if (lastRecoveryElapsedMs > 0L && (now - lastRecoveryElapsedMs) < RECOVERY_COOLDOWN_MS) {
            if (onFinished != null) {
                MAIN.post(onFinished);
            }
            return;
        }
        if (!RECOVERING.compareAndSet(false, true)) {
            if (onFinished != null) {
                MAIN.postDelayed(onFinished, RECOVERY_TOGGLE_DELAY_MS + RECOVERY_POLL_STEP_MS * 3L);
            }
            return;
        }
        lastRecoveryElapsedMs = now;
        final ComponentName cn = new ComponentName(app, ScreenCaptureService.class);
        final String fullName = cn.flattenToString();
        try {
            String current = Settings.Secure.getString(
                    app.getContentResolver(), Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES);
            List<String> withoutSelf = filterOutService(current, cn);
            Log.i(TAG, "auto-recovering detached ScreenCaptureService via Settings.Secure toggle");
            Settings.Secure.putString(
                    app.getContentResolver(),
                    Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES,
                    TextUtils.join(":", withoutSelf));
        } catch (Throwable t) {
            Log.w(TAG, "failed to detach ScreenCaptureService during auto-recovery", t);
            RECOVERING.set(false);
            if (onFinished != null) {
                MAIN.post(onFinished);
            }
            return;
        }

        MAIN.postDelayed(() -> {
            try {
                String current = Settings.Secure.getString(
                        app.getContentResolver(), Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES);
                List<String> restored = filterOutService(current, cn);
                restored.add(fullName);
                Settings.Secure.putString(
                        app.getContentResolver(),
                        Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES,
                        TextUtils.join(":", restored));
                Settings.Secure.putInt(
                        app.getContentResolver(), Settings.Secure.ACCESSIBILITY_ENABLED, 1);
            } catch (Throwable t) {
                Log.w(TAG, "failed to re-enable ScreenCaptureService during auto-recovery", t);
                RECOVERING.set(false);
                if (onFinished != null) {
                    onFinished.run();
                }
                return;
            }
            pollRecovered(app, SystemClock.elapsedRealtime() + RECOVERY_POLL_MAX_MS, onFinished);
        }, RECOVERY_TOGGLE_DELAY_MS);
    }

    private static void pollRecovered(final Context app, final long deadlineMs, final Runnable onFinished) {
        if (isAvailable(app) || SystemClock.elapsedRealtime() >= deadlineMs) {
            RECOVERING.set(false);
            FloatingAssistantService.onScreenCaptureAvailabilityChanged();
            if (onFinished != null) {
                onFinished.run();
            }
            return;
        }
        MAIN.postDelayed(() -> pollRecovered(app, deadlineMs, onFinished), RECOVERY_POLL_STEP_MS);
    }

    private static List<String> filterOutService(String rawEnabled, ComponentName target) {
        List<String> out = new ArrayList<>();
        if (TextUtils.isEmpty(rawEnabled)) {
            return out;
        }
        String full = target.flattenToString();
        String shortName = target.flattenToShortString();
        for (String raw : rawEnabled.split(":")) {
            String item = raw.trim();
            if (item.isEmpty()) {
                continue;
            }
            if (full.equalsIgnoreCase(item) || shortName.equalsIgnoreCase(item)) {
                continue;
            }
            ComponentName parsed = ComponentName.unflattenFromString(item);
            if (target.equals(parsed)) {
                continue;
            }
            out.add(item);
        }
        return out;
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
        final Context appContext = context.getApplicationContext() != null
                ? context.getApplicationContext()
                : context;
        if (isDeviceLocked(appContext)) {
            MAIN.post(() -> callback.onCaptured(null, "Экран заблокирован"));
            return;
        }
        final ScreenCaptureService localSvc = instance;
        if (localSvc != null) {
            performCapture(localSvc, appContext, true, callback);
            return;
        }
        if (!isAvailable(appContext)) {
            deletePidMarker(appContext);
            MAIN.post(() -> callback.onCaptured(null, "not_enabled"));
            return;
        }

        final AtomicBoolean done = new AtomicBoolean(false);
        final Runnable timeout = () -> {
            if (done.compareAndSet(false, true)) {
                Log.w(TAG, "remote screen capture timed out");
                deletePidMarker(appContext);
                FloatingAssistantService.onScreenCaptureAvailabilityChanged();
                callback.onCaptured(null, "not_enabled");
            }
        };
        MAIN.postDelayed(timeout, IPC_TIMEOUT_MS);

        ResultReceiver localReceiver = new ResultReceiver(MAIN) {
            @Override
            protected void onReceiveResult(int resultCode, Bundle resultData) {
                MAIN.removeCallbacks(timeout);
                String path = resultData != null ? resultData.getString(EXTRA_PATH) : null;
                String err = resultData != null ? resultData.getString(EXTRA_ERROR) : null;
                if (FloatingAssistantService.isLocked()) {
                    deleteCaptureFile(path);
                    if (done.compareAndSet(false, true)) {
                        callback.onCaptured(null, "Приложение заблокировано");
                    }
                    return;
                }
                if ("not_enabled".equals(err)) {
                    deletePidMarker(appContext);
                    FloatingAssistantService.onScreenCaptureAvailabilityChanged();
                }
                if (done.compareAndSet(false, true)) {
                    if (resultCode == Activity.RESULT_OK && !TextUtils.isEmpty(path)) {
                        callback.onCaptured(path, null);
                    } else {
                        callback.onCaptured(
                                null, !TextUtils.isEmpty(err) ? err : "Снимок экрана недоступен");
                    }
                } else {
                    deleteCaptureFile(path);
                }
            }
        };

        try {
            ResultReceiver ipcReceiver = toIpcResultReceiver(localReceiver);
            Intent intent = new Intent(ACTION_CAPTURE);
            intent.setPackage(appContext.getPackageName());
            intent.putExtra(EXTRA_RECEIVER, ipcReceiver);
            appContext.sendBroadcast(intent);
        } catch (Throwable t) {
            Log.w(TAG, "failed to dispatch remote screen capture", t);
            MAIN.removeCallbacks(timeout);
            if (done.compareAndSet(false, true)) {
                deletePidMarker(appContext);
                FloatingAssistantService.onScreenCaptureAvailabilityChanged();
                MAIN.post(() -> callback.onCaptured(null, "not_enabled"));
            }
        }
    }

    private static void performCapture(
            final ScreenCaptureService svc,
            final Context appContext,
            final boolean checkAppLock,
            final Callback callback) {
        final AtomicBoolean done = new AtomicBoolean(false);
        final Runnable timeout = () -> {
            if (done.compareAndSet(false, true)) {
                callback.onCaptured(null, "Таймаут снимка экрана");
            }
        };
        MAIN.postDelayed(timeout, LOCAL_TIMEOUT_MS);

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
                                if (checkAppLock && FloatingAssistantService.isLocked()) {
                                    err = "Приложение заблокировано";
                                } else if (isDeviceLocked(appContext)) {
                                    err = "Экран заблокирован";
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
                                                File dir = new File(appContext.getCacheDir(), SHARE_DIR_NAME);
                                                if (!dir.exists()) {
                                                    //noinspection ResultOfMethodCallIgnored
                                                    dir.mkdirs();
                                                }
                                                File file = new File(
                                                        dir, "screen_" + System.currentTimeMillis() + ".jpg");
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
                                } else {
                                    deleteCaptureFile(finalPath);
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
                                svc.cleanupConnection();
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

    private static ResultReceiver toIpcResultReceiver(ResultReceiver local) {
        Parcel parcel = Parcel.obtain();
        try {
            local.writeToParcel(parcel, 0);
            parcel.setDataPosition(0);
            return ResultReceiver.CREATOR.createFromParcel(parcel);
        } finally {
            parcel.recycle();
        }
    }

    @SuppressWarnings("deprecation")
    private static ResultReceiver getResultReceiverExtra(Intent intent) {
        if (intent == null) {
            return null;
        }
        try {
            if (Build.VERSION.SDK_INT >= 33) {
                return intent.getParcelableExtra(EXTRA_RECEIVER, ResultReceiver.class);
            }
            return intent.getParcelableExtra(EXTRA_RECEIVER);
        } catch (Throwable t) {
            Log.w(TAG, "failed to unparcel capture result receiver", t);
            return null;
        }
    }

    private static void sendCaptureResult(ResultReceiver rr, String path, String error) {
        if (rr == null) {
            return;
        }
        Bundle data = new Bundle();
        if (!TextUtils.isEmpty(path)) {
            data.putString(EXTRA_PATH, path);
            rr.send(Activity.RESULT_OK, data);
        } else {
            if (!TextUtils.isEmpty(error)) {
                data.putString(EXTRA_ERROR, error);
            }
            rr.send(Activity.RESULT_CANCELED, data);
        }
    }

    private static boolean isDeviceLocked(Context context) {
        if (context == null) {
            return true;
        }
        try {
            KeyguardManager km = (KeyguardManager) context.getSystemService(Context.KEYGUARD_SERVICE);
            return km != null && km.isKeyguardLocked();
        } catch (Throwable ignored) {
            return true;
        }
    }

    private static File pidFile(Context context) {
        Context app = context.getApplicationContext() != null ? context.getApplicationContext() : context;
        File base = app.getNoBackupFilesDir();
        if (base == null) {
            base = app.getFilesDir();
        }
        if (base == null) {
            base = app.getCacheDir();
        }
        return new File(new File(base, SHARE_DIR_NAME), PID_FILE_NAME);
    }

    private static void writePidMarker(Context context) {
        try {
            File target = pidFile(context);
            File dir = target.getParentFile();
            if (dir != null && !dir.exists()) {
                //noinspection ResultOfMethodCallIgnored
                dir.mkdirs();
            }
            byte[] bytes = String.valueOf(Process.myPid()).getBytes(StandardCharsets.UTF_8);
            File tmp = new File(dir, PID_FILE_NAME + ".tmp");
            try (FileOutputStream fos = new FileOutputStream(tmp)) {
                fos.write(bytes);
                fos.flush();
            }
            if (!tmp.renameTo(target)) {
                //noinspection ResultOfMethodCallIgnored
                tmp.delete();
                try (FileOutputStream fos = new FileOutputStream(target)) {
                    fos.write(bytes);
                    fos.flush();
                }
            }
        } catch (Throwable t) {
            Log.w(TAG, "failed to write capture pid marker", t);
        }
    }

    private static void deletePidMarkerIfMine(Context context) {
        try {
            File target = pidFile(context);
            if (!target.exists()) {
                return;
            }
            String content = readSmallFile(target, 64);
            String mine = String.valueOf(Process.myPid());
            if (content == null || content.trim().isEmpty() || mine.equals(content.trim())) {
                //noinspection ResultOfMethodCallIgnored
                target.delete();
            }
        } catch (Throwable ignored) {
        }
    }

    private static void deletePidMarker(Context context) {
        try {
            File target = pidFile(context);
            if (target.exists()) {
                //noinspection ResultOfMethodCallIgnored
                target.delete();
            }
        } catch (Throwable ignored) {
        }
    }

    private static String readSmallFile(File file, int maxBytes) {
        if (file == null || !file.exists()) {
            return null;
        }
        try (FileInputStream fis = new FileInputStream(file)) {
            byte[] buf = new byte[maxBytes];
            int total = 0;
            while (total < maxBytes) {
                int n = fis.read(buf, total, maxBytes - total);
                if (n <= 0) {
                    break;
                }
                total += n;
            }
            if (total <= 0) {
                return "";
            }
            return new String(buf, 0, total, StandardCharsets.UTF_8);
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static void deleteCaptureFile(String path) {
        if (TextUtils.isEmpty(path)) {
            return;
        }
        try {
            File f = new File(path);
            File parent = f.getParentFile();
            if (parent != null && SHARE_DIR_NAME.equals(parent.getName()) && f.exists()) {
                //noinspection ResultOfMethodCallIgnored
                f.delete();
            }
        } catch (Throwable ignored) {
        }
    }

    private static void notifyStateChanged(Context context) {
        if (context == null) {
            return;
        }
        try {
            Intent intent = new Intent(ACTION_STATE_CHANGED);
            intent.setPackage(context.getPackageName());
            context.sendBroadcast(intent);
        } catch (Throwable t) {
            Log.w(TAG, "failed to broadcast capture state change", t);
        }
    }
}
