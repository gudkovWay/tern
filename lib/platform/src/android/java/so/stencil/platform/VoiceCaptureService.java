package so.stencil.platform;

import android.animation.Animator;
import android.animation.AnimatorListenerAdapter;
import android.animation.ValueAnimator;
import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.SharedPreferences;
import android.content.pm.ServiceInfo;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.LinearGradient;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PixelFormat;
import android.graphics.RadialGradient;
import android.graphics.RectF;
import android.graphics.Shader;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.text.TextUtils;
import android.util.DisplayMetrics;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.view.animation.DecelerateInterpolator;
import android.view.animation.LinearInterpolator;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.util.Arrays;
import java.util.Locale;

/**
 * Temporary microphone foreground service and draggable corner mascot pill for
 * in-app chat dictation ({@code phone_voice.rs}).
 *
 * Lifecycle & security invariants:
 * - Started only while {@link StencilActivity} is in the foreground on explicit
 *   mic tap, and immediately promoted to a {@code microphone} foreground service
 *   so Android 11–16 never silences {@link VoiceRecorder} when the user switches
 *   to Telegram or another app.
 * - Releases the microphone and removes its quiet ongoing notification the moment
 *   recording stops or cancels (zero persistent notification at rest).
 * - Unconditionally cancels recording, wipes captured PCM, hides the floating
 *   pill, and stops itself on {@code ACTION_SCREEN_OFF} or biometric app lock.
 * - Shows the floating mascot pill ONLY while {@code !hostForeground} and
 *   {@code Settings.canDrawOverlays(this)}; without overlay permission, capture
 *   still continues via the microphone FGS with notification action buttons.
 */
public final class VoiceCaptureService extends Service {
    private static final String TAG = "stencil";
    private static final String CHANNEL_ID = "tern_voice_capture";
    private static final int NOTIFICATION_ID = 0x5643; // "VC"
    private static final String PREFS = "stencil_voice_pill";
    private static final String PREF_Y_RATIO = "pill_y_ratio";
    private static final String PREF_RIGHT = "pill_right";

    // Event kinds mirrored in `lib/platform/src/android/device_bridge.rs`.
    static final int EV_STARTED = 1;
    static final int EV_PAUSED = 2;
    static final int EV_RESUMED = 3;
    static final int EV_FINISHED = 4;
    static final int EV_CANCELLED = 5;
    static final int EV_FAILED = 6;

    // Post-recording delivery status codes from Rust `phone_voice.rs`.
    static final int STATUS_CLEAR = 0;
    static final int STATUS_TRANSCRIBING = 1;
    static final int STATUS_DELIVERED = 2;
    static final int STATUS_QUEUED = 3;
    static final int STATUS_ERROR = 4;

    private static final String ACTION_START = "so.stencil.platform.voice.START";
    private static final String ACTION_OVERLAY_START = "so.stencil.platform.voice.OVERLAY_START";
    private static final String ACTION_PAUSE = "so.stencil.platform.voice.PAUSE";
    private static final String ACTION_RESUME = "so.stencil.platform.voice.RESUME";
    private static final String ACTION_TOGGLE_PAUSE = "so.stencil.platform.voice.TOGGLE_PAUSE";
    private static final String ACTION_FINISH = "so.stencil.platform.voice.FINISH";
    private static final String ACTION_CANCEL = "so.stencil.platform.voice.CANCEL";
    private static final String EXTRA_CAPTURE_ID = "capture_id";
    private static final String EXTRA_TARGET_LABEL = "target_label";

    interface OverlayCallback {
        void onStarted(long captureId);
        void onFinished(long captureId, byte[] pcm);
        void onCancelled(long captureId, String error);
    }

    // Dark cloud-glass & ChromaticRimAurora palette aligned with FloatingAssistantService.
    private static final int COL_PILL_BG = 0xEB181B22;
    private static final int COL_PILL_BORDER = 0x2EFFFFFF;
    private static final int COL_SUB_BTN = 0x1AFFFFFF;
    private static final int COL_TEXT_PRIMARY = 0xFFF5F6FA;
    private static final int COL_TEXT_SECONDARY = 0xFFB9BFCC;
    private static final int COL_REC_DOT = 0xFFFF6B6B;
    private static final int COL_PAUSED_DOT = 0xFFE5B567;
    private static final int COL_ACCENT = 0xFFFF967A;
    private static final int COL_AURORA_EMBER = 0xFFFF8F71;
    private static final int COL_AURORA_VIOLET = 0xFFA87FFB;
    private static final int COL_AURORA_CYAN = 0xFF4BC8D7;
    private static final int COL_DONE_BG = 0xFFE07A5F;
    private static final int COL_DONE_INK = 0xFF191C22;
    private static final int COL_OK = 0xFF4DA3FF;
    private static final int COL_ERROR = 0xFFFF918E;

    private static final int AURORA_MODE_LIVE = 1;
    private static final int AURORA_MODE_PAUSED = 2;
    private static final int AURORA_MODE_TRANSCRIBING = 3;
    private static final int AURORA_MODE_DONE = 4;
    private static final int AURORA_MODE_ERROR = 5;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static volatile VoiceCaptureService instance;
    private static volatile boolean hostForeground = true;
    private static volatile OverlayCallback pendingOverlayCallback;

    private WindowManager wm;
    private BroadcastReceiver screenOffReceiver;

    private int activeOwner = VoiceRecorder.OWNER_NONE;
    private OverlayCallback overlayCallback;
    private long activeCaptureId = 0L;
    private String targetLabel = "Чат";
    private boolean recording = false;
    private boolean paused = false;
    private boolean foregroundPromoted = false;
    private int deliveryStatus = STATUS_CLEAR;
    private String deliveryMessage = "";

    // Floating corner mascot pill views (mounted only while !hostForeground).
    private FrameLayout pillWindowRoot;
    private ChromaticAuroraPillLayout pillRoot;
    private WindowManager.LayoutParams pillParams;
    private FloatingAssistantService.MascotView mascotView;
    private View recDotView;
    private TextView badgeView;
    private TextView timerOrStatusView;
    private FrameLayout pauseBtn;
    private FloatingAssistantService.GlyphView pauseGlyph;
    private FrameLayout cancelBtn;
    private FrameLayout doneBtn;
    private boolean pillOnRight = true;
    private ValueAnimator launchAnim;
    private boolean launchAnimRunning = false;

    private float downRawX;
    private float downRawY;
    private int startX;
    private int startY;
    private boolean dragging;

    private final Runnable tickLoop = new Runnable() {
        @Override
        public void run() {
            if (!recording) {
                return;
            }
            if (pillRoot != null && pillRoot.getVisibility() == View.VISIBLE) {
                long ms = VoiceRecorder.capturedMs();
                int secs = (int) (ms / 1000L);
                if (timerOrStatusView != null) {
                    timerOrStatusView.setText(
                            String.format(Locale.US, "%d:%02d", secs / 60, secs % 60));
                }
                float rms = paused ? 0f : VoiceRecorder.rmsLevel();
                if (mascotView != null) {
                    mascotView.setListeningLevel(rms);
                }
                if (pillRoot != null) {
                    pillRoot.setAudioLevel(rms);
                }
            }
            MAIN.postDelayed(this, 65L);
        }
    };

    private final Runnable autoHideStatus = () -> {
        if (!recording) {
            clearAndStop();
        }
    };

    private final VoiceRecorder.Listener recorderListener = new VoiceRecorder.Listener() {
        @Override
        public void onLimitReached(long captureId, byte[] pcm) {
            MAIN.post(() -> handleLimitReached(captureId, pcm));
        }

        @Override
        public void onReadError(long captureId, String error) {
            MAIN.post(() -> handleReadError(captureId, error));
        }
    };

    // ── Static API called from StencilActivity / JNI ─────────────────────────

    static String startCapture(Activity activity, long captureId, String label) {
        if (!VoiceRecorder.hasPermission(activity)) {
            activity.requestPermissions(
                    new String[] {VoiceRecorder.RECORD_AUDIO}, VoiceRecorder.PERMISSION_REQUEST);
            return "permission_requested";
        }
        if (activity instanceof StencilActivity && ((StencilActivity) activity).isAppLocked()) {
            return "error: Приложение заблокировано";
        }
        if (VoiceRecorder.isRecording()) {
            return "error: Микрофон уже занят";
        }
        Intent intent = new Intent(activity, VoiceCaptureService.class);
        intent.setAction(ACTION_START);
        intent.putExtra(EXTRA_CAPTURE_ID, captureId);
        intent.putExtra(EXTRA_TARGET_LABEL, sanitizeLabel(label));
        try {
            if (Build.VERSION.SDK_INT >= 26) {
                activity.startForegroundService(intent);
            } else {
                activity.startService(intent);
            }
            return "starting";
        } catch (Throwable t) {
            Log.w(TAG, "failed to start VoiceCaptureService", t);
            return "error: " + (t.getMessage() != null ? t.getMessage() : "FGS start failed");
        }
    }

    static String startOverlayCapture(Context context, long captureId, OverlayCallback callback) {
        if (!VoiceRecorder.hasPermission(context)) {
            return "error: Разрешите микрофон в приложении";
        }
        if (FloatingAssistantService.isLocked()) {
            return "error: Приложение заблокировано";
        }
        if (VoiceRecorder.isRecording()) {
            return "error: Микрофон уже занят";
        }
        pendingOverlayCallback = callback;
        Intent intent = new Intent(context, VoiceCaptureService.class);
        intent.setAction(ACTION_OVERLAY_START);
        intent.putExtra(EXTRA_CAPTURE_ID, captureId);
        try {
            if (Build.VERSION.SDK_INT >= 26) {
                context.startForegroundService(intent);
            } else {
                context.startService(intent);
            }
            return "starting";
        } catch (Throwable t) {
            pendingOverlayCallback = null;
            Log.w(TAG, "failed to start overlay VoiceCaptureService", t);
            return "error: " + (t.getMessage() != null ? t.getMessage() : "FGS start failed");
        }
    }

    static boolean pauseOverlayCapture(long captureId) {
        VoiceCaptureService svc = instance;
        if (svc != null && svc.activeOwner == VoiceRecorder.OWNER_OVERLAY
                && svc.activeCaptureId == captureId) {
            MAIN.post(() -> svc.handlePause(captureId));
            return true;
        }
        return VoiceRecorder.pauseOwned(VoiceRecorder.OWNER_OVERLAY, captureId);
    }

    static boolean resumeOverlayCapture(long captureId) {
        VoiceCaptureService svc = instance;
        if (svc != null && svc.activeOwner == VoiceRecorder.OWNER_OVERLAY
                && svc.activeCaptureId == captureId) {
            MAIN.post(() -> svc.handleResume(captureId));
            return true;
        }
        return VoiceRecorder.resumeOwned(VoiceRecorder.OWNER_OVERLAY, captureId);
    }

    static void finishOverlayCapture(long captureId) {
        VoiceCaptureService svc = instance;
        if (svc != null && svc.activeOwner == VoiceRecorder.OWNER_OVERLAY
                && svc.activeCaptureId == captureId) {
            MAIN.post(() -> svc.handleFinish(captureId));
        } else {
            OverlayCallback cb = pendingOverlayCallback;
            pendingOverlayCallback = null;
            byte[] pcm = VoiceRecorder.stopOwned(VoiceRecorder.OWNER_OVERLAY, captureId);
            if (cb != null) {
                cb.onFinished(captureId, pcm);
            } else if (pcm != null) {
                Arrays.fill(pcm, (byte) 0);
            }
        }
    }

    static void cancelOverlayCapture(long captureId) {
        pendingOverlayCallback = null;
        VoiceCaptureService svc = instance;
        if (svc != null && svc.activeOwner == VoiceRecorder.OWNER_OVERLAY
                && (captureId == 0L || svc.activeCaptureId == captureId)) {
            MAIN.post(() -> svc.handleCancel(captureId, true));
        } else if (VoiceRecorder.isOwnedBy(VoiceRecorder.OWNER_OVERLAY, captureId)) {
            VoiceRecorder.cancelOwned(VoiceRecorder.OWNER_OVERLAY, captureId);
        }
    }

    static void pauseCapture(Context context, long captureId) {
        VoiceCaptureService svc = instance;
        if (svc != null) {
            MAIN.post(() -> svc.handlePause(captureId));
        }
    }

    static void resumeCapture(Context context, long captureId) {
        VoiceCaptureService svc = instance;
        if (svc != null) {
            MAIN.post(() -> svc.handleResume(captureId));
        }
    }

    static void finishCapture(Context context, long captureId) {
        VoiceCaptureService svc = instance;
        if (svc != null) {
            MAIN.post(() -> svc.handleFinish(captureId));
        } else if (VoiceRecorder.isOwnedBy(VoiceRecorder.OWNER_DICTATION, captureId)) {
            byte[] pcm = VoiceRecorder.stopOwned(VoiceRecorder.OWNER_DICTATION, captureId);
            StencilActivity.deliverDictationEvent(captureId, EV_FINISHED, "", pcm);
        }
    }

    static void cancelCapture(Context context, long captureId) {
        VoiceCaptureService svc = instance;
        if (svc != null) {
            MAIN.post(() -> svc.handleCancel(captureId, true));
        } else if (VoiceRecorder.isOwnedBy(VoiceRecorder.OWNER_DICTATION, captureId)) {
            VoiceRecorder.cancelOwned(VoiceRecorder.OWNER_DICTATION, captureId);
        }
    }

    static void updateDeliveryStatus(long captureId, int status, String message) {
        VoiceCaptureService svc = instance;
        if (svc != null) {
            MAIN.post(() -> svc.handleDeliveryStatus(captureId, status, message));
        }
    }

    static boolean isActive() {
        VoiceCaptureService svc = instance;
        return svc != null && (svc.recording || svc.deliveryStatus != STATUS_CLEAR);
    }

    static void setHostForeground(boolean foreground) {
        if (hostForeground == foreground) {
            return;
        }
        hostForeground = foreground;
        VoiceCaptureService svc = instance;
        if (svc != null) {
            MAIN.post(svc::syncPillVisibility);
        }
    }

    static void onAppLocked(Context context) {
        pendingOverlayCallback = null;
        VoiceCaptureService svc = instance;
        if (svc != null) {
            MAIN.post(() -> svc.handleCancel(svc.activeCaptureId, true));
        } else if (VoiceRecorder.activeOwner() == VoiceRecorder.OWNER_DICTATION) {
            long id = VoiceRecorder.activeCaptureId();
            VoiceRecorder.cancelOwned(VoiceRecorder.OWNER_DICTATION, id);
            StencilActivity.deliverDictationEvent(id, EV_CANCELLED, "", new byte[0]);
        } else if (VoiceRecorder.activeOwner() == VoiceRecorder.OWNER_OVERLAY) {
            long id = VoiceRecorder.activeCaptureId();
            VoiceRecorder.cancelOwned(VoiceRecorder.OWNER_OVERLAY, id);
        }
    }

    // ── Service lifecycle ────────────────────────────────────────────────────

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public void onCreate() {
        super.onCreate();
        instance = this;
        wm = (WindowManager) getSystemService(WINDOW_SERVICE);
        registerScreenOff();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent != null ? intent.getAction() : null;
        if (action == null) {
            if (!recording && deliveryStatus == STATUS_CLEAR) {
                stopSelf();
            }
            return START_NOT_STICKY;
        }
        long reqCaptureId = intent.getLongExtra(EXTRA_CAPTURE_ID, activeCaptureId);
        switch (action) {
            case ACTION_START:
                handleStart(reqCaptureId, intent.getStringExtra(EXTRA_TARGET_LABEL));
                break;
            case ACTION_OVERLAY_START:
                handleOverlayStart(reqCaptureId);
                break;
            case ACTION_PAUSE:
                handlePause(reqCaptureId);
                break;
            case ACTION_RESUME:
                handleResume(reqCaptureId);
                break;
            case ACTION_TOGGLE_PAUSE:
                if (paused) {
                    handleResume(reqCaptureId);
                } else {
                    handlePause(reqCaptureId);
                }
                break;
            case ACTION_FINISH:
                handleFinish(reqCaptureId);
                break;
            case ACTION_CANCEL:
                handleCancel(reqCaptureId, true);
                break;
            default:
                break;
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        super.onDestroy();
        MAIN.removeCallbacks(tickLoop);
        MAIN.removeCallbacks(autoHideStatus);
        if (recording) {
            long id = activeCaptureId;
            int owner = activeOwner;
            OverlayCallback cb = overlayCallback;
            recording = false;
            paused = false;
            activeOwner = VoiceRecorder.OWNER_NONE;
            overlayCallback = null;
            StencilActivity.setVoiceKeepScreenOn(false);
            VoiceRecorder.cancelOwned(owner, id);
            if (owner == VoiceRecorder.OWNER_OVERLAY) {
                if (cb != null) {
                    cb.onCancelled(id, "");
                }
            } else {
                StencilActivity.deliverDictationEvent(id, EV_CANCELLED, "", new byte[0]);
            }
        } else {
            StencilActivity.setVoiceKeepScreenOn(false);
        }
        FloatingAssistantService.setDictationOverlayActive(false);
        removePill();
        if (screenOffReceiver != null) {
            try {
                unregisterReceiver(screenOffReceiver);
            } catch (Exception ignored) {
            }
            screenOffReceiver = null;
        }
        if (instance == this) {
            instance = null;
        }
    }

    private void registerScreenOff() {
        if (screenOffReceiver != null) {
            return;
        }
        screenOffReceiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                if (intent != null && Intent.ACTION_SCREEN_OFF.equals(intent.getAction())) {
                    // Fail-closed unconditionally when the screen turns off, even
                    // if biometric app lock is disabled.
                    MAIN.post(() -> handleCancel(activeCaptureId, true));
                }
            }
        };
        IntentFilter filter = new IntentFilter(Intent.ACTION_SCREEN_OFF);
        if (Build.VERSION.SDK_INT >= 33) {
            registerReceiver(screenOffReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(screenOffReceiver, filter);
        }
    }

    // ── Capture state transitions ────────────────────────────────────────────

    private void handleStart(long captureId, String label) {
        MAIN.removeCallbacks(autoHideStatus);
        if (recording) {
            if (activeCaptureId == captureId) {
                return;
            }
            StencilActivity.deliverDictationEvent(
                    captureId, EV_FAILED, "Микрофон уже занят", new byte[0]);
            return;
        }
        if (FloatingAssistantService.isLocked()) {
            StencilActivity.deliverDictationEvent(
                    captureId, EV_FAILED, "Приложение заблокировано", new byte[0]);
            clearAndStop();
            return;
        }
        activeOwner = VoiceRecorder.OWNER_DICTATION;
        overlayCallback = null;
        activeCaptureId = captureId;
        targetLabel = sanitizeLabel(label);
        deliveryStatus = STATUS_CLEAR;
        deliveryMessage = "";

        if (!promoteForeground()) {
            StencilActivity.deliverDictationEvent(
                    captureId, EV_FAILED, "Не удалось запустить фоновый сервис микрофона", new byte[0]);
            clearAndStop();
            return;
        }

        String res = VoiceRecorder.startOwned(
                this, VoiceRecorder.OWNER_DICTATION, captureId, recorderListener);
        if (!"ok".equals(res)) {
            String msg = res.startsWith("error:") ? res.substring(6).trim() : res;
            StencilActivity.deliverDictationEvent(captureId, EV_FAILED, msg, new byte[0]);
            clearAndStop();
            return;
        }

        recording = true;
        paused = false;
        StencilActivity.setVoiceKeepScreenOn(true);
        FloatingAssistantService.setDictationOverlayActive(true);
        StencilActivity.deliverDictationEvent(captureId, EV_STARTED, "", new byte[0]);
        updateNotification();
        syncPillVisibility();
        MAIN.removeCallbacks(tickLoop);
        MAIN.post(tickLoop);
    }

    private void handleOverlayStart(long captureId) {
        MAIN.removeCallbacks(autoHideStatus);
        OverlayCallback cb = pendingOverlayCallback;
        pendingOverlayCallback = null;
        if (recording) {
            if (cb != null) {
                cb.onCancelled(captureId, "Микрофон уже занят");
            }
            return;
        }
        if (FloatingAssistantService.isLocked()) {
            if (cb != null) {
                cb.onCancelled(captureId, "Приложение заблокировано");
            }
            clearAndStop();
            return;
        }
        activeOwner = VoiceRecorder.OWNER_OVERLAY;
        overlayCallback = cb;
        activeCaptureId = captureId;
        targetLabel = "Голос";
        deliveryStatus = STATUS_CLEAR;
        deliveryMessage = "";

        if (!promoteForeground()) {
            if (cb != null) {
                cb.onCancelled(captureId, "Микрофон недоступен в фоне");
            }
            clearAndStop();
            return;
        }

        String res = VoiceRecorder.startOwned(
                this, VoiceRecorder.OWNER_OVERLAY, captureId, recorderListener);
        if (!"ok".equals(res)) {
            String msg = res.startsWith("error:") ? res.substring(6).trim() : res;
            if (cb != null) {
                cb.onCancelled(captureId, msg);
            }
            clearAndStop();
            return;
        }

        recording = true;
        paused = false;
        updateNotification();
        if (cb != null) {
            cb.onStarted(captureId);
        }
    }

    private void handlePause(long captureId) {
        if (!recording || activeCaptureId != captureId || paused) {
            return;
        }
        if (!VoiceRecorder.pauseOwned(activeOwner, captureId)) {
            return;
        }
        paused = true;
        updateNotification();
        if (activeOwner == VoiceRecorder.OWNER_DICTATION) {
            StencilActivity.setVoiceKeepScreenOn(false);
            refreshPillState();
            StencilActivity.deliverDictationEvent(captureId, EV_PAUSED, "", new byte[0]);
        }
    }

    private void handleResume(long captureId) {
        if (!recording || activeCaptureId != captureId || !paused) {
            return;
        }
        if (!VoiceRecorder.resumeOwned(activeOwner, captureId)) {
            return;
        }
        paused = false;
        updateNotification();
        if (activeOwner == VoiceRecorder.OWNER_DICTATION) {
            StencilActivity.setVoiceKeepScreenOn(true);
            refreshPillState();
            StencilActivity.deliverDictationEvent(captureId, EV_RESUMED, "", new byte[0]);
        }
    }

    private void handleFinish(long captureId) {
        if (!recording || activeCaptureId != captureId) {
            return;
        }
        MAIN.removeCallbacks(tickLoop);
        int owner = activeOwner;
        OverlayCallback cb = overlayCallback;
        recording = false;
        paused = false;
        byte[] pcm = VoiceRecorder.stopOwned(owner, captureId);
        demoteForeground();
        if (owner == VoiceRecorder.OWNER_OVERLAY) {
            overlayCallback = null;
            clearAndStop();
            if (cb != null) {
                cb.onFinished(captureId, pcm);
            } else if (pcm != null) {
                Arrays.fill(pcm, (byte) 0);
            }
            return;
        }
        StencilActivity.setVoiceKeepScreenOn(false);
        StencilActivity.deliverDictationEvent(captureId, EV_FINISHED, "", pcm);
        onRecordingEndedForPcm(pcm);
    }

    private void handleLimitReached(long captureId, byte[] pcm) {
        if (!recording || activeCaptureId != captureId) {
            if (pcm != null) {
                Arrays.fill(pcm, (byte) 0);
            }
            return;
        }
        MAIN.removeCallbacks(tickLoop);
        int owner = activeOwner;
        OverlayCallback cb = overlayCallback;
        recording = false;
        paused = false;
        demoteForeground();
        if (owner == VoiceRecorder.OWNER_OVERLAY) {
            overlayCallback = null;
            clearAndStop();
            if (cb != null) {
                cb.onFinished(captureId, pcm);
            } else if (pcm != null) {
                Arrays.fill(pcm, (byte) 0);
            }
            return;
        }
        StencilActivity.setVoiceKeepScreenOn(false);
        StencilActivity.deliverDictationEvent(captureId, EV_FINISHED, "limit", pcm);
        onRecordingEndedForPcm(pcm);
    }

    private void handleReadError(long captureId, String error) {
        if (!recording || activeCaptureId != captureId) {
            return;
        }
        MAIN.removeCallbacks(tickLoop);
        int owner = activeOwner;
        OverlayCallback cb = overlayCallback;
        recording = false;
        paused = false;
        demoteForeground();
        if (owner == VoiceRecorder.OWNER_OVERLAY) {
            overlayCallback = null;
            clearAndStop();
            if (cb != null) {
                cb.onCancelled(captureId, error != null ? error : "Ошибка микрофона");
            }
            return;
        }
        StencilActivity.setVoiceKeepScreenOn(false);
        StencilActivity.deliverDictationEvent(captureId, EV_FAILED, error, new byte[0]);
        clearAndStop();
    }

    private void onRecordingEndedForPcm(byte[] pcm) {
        if (pcm == null || pcm.length < 1600 || hostForeground
                || !FloatingAssistantService.canDrawOverlays(this)) {
            clearAndStop();
            return;
        }
        deliveryStatus = STATUS_TRANSCRIBING;
        deliveryMessage = "Распознаю…";
        syncPillVisibility();
        refreshPillState();
        // Safety deadline in case the host never replies while backgrounded.
        MAIN.removeCallbacks(autoHideStatus);
        MAIN.postDelayed(autoHideStatus, 45000L);
    }

    private void handleCancel(long captureId, boolean notifyNative) {
        MAIN.removeCallbacks(tickLoop);
        MAIN.removeCallbacks(autoHideStatus);
        boolean wasActive = recording && (captureId == 0L || activeCaptureId == captureId);
        int owner = activeOwner;
        OverlayCallback cb = overlayCallback;
        overlayCallback = null;
        if (wasActive) {
            long id = activeCaptureId;
            recording = false;
            paused = false;
            VoiceRecorder.cancelOwned(owner, id);
            if (owner == VoiceRecorder.OWNER_OVERLAY) {
                if (notifyNative && cb != null) {
                    cb.onCancelled(id, "");
                }
            } else if (notifyNative) {
                StencilActivity.deliverDictationEvent(id, EV_CANCELLED, "", new byte[0]);
            }
        }
        clearAndStop();
    }

    private void handleDeliveryStatus(long captureId, int status, String message) {
        if (recording || activeCaptureId != captureId) {
            return;
        }
        MAIN.removeCallbacks(autoHideStatus);
        if (status == STATUS_CLEAR || hostForeground
                || !FloatingAssistantService.canDrawOverlays(this)) {
            clearAndStop();
            return;
        }
        deliveryStatus = status;
        deliveryMessage = message != null ? message : "";
        syncPillVisibility();
        refreshPillState();
        long delayMs = (status == STATUS_TRANSCRIBING) ? 45000L
                : (status == STATUS_ERROR ? 4200L : 2200L);
        MAIN.postDelayed(autoHideStatus, delayMs);
    }

    private void clearAndStop() {
        MAIN.removeCallbacks(tickLoop);
        MAIN.removeCallbacks(autoHideStatus);
        recording = false;
        paused = false;
        activeOwner = VoiceRecorder.OWNER_NONE;
        overlayCallback = null;
        StencilActivity.setVoiceKeepScreenOn(false);
        deliveryStatus = STATUS_CLEAR;
        deliveryMessage = "";
        demoteForeground();
        FloatingAssistantService.setDictationOverlayActive(false);
        removePill();
        stopSelf();
    }

    // ── Foreground Service & quiet ongoing notification ──────────────────────

    private boolean promoteForeground() {
        ensureChannel();
        Notification notif = buildNotification();
        try {
            if (Build.VERSION.SDK_INT >= 30) {
                startForeground(
                        NOTIFICATION_ID,
                        notif,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
            } else {
                startForeground(NOTIFICATION_ID, notif);
            }
            foregroundPromoted = true;
            return true;
        } catch (Throwable t) {
            Log.w(TAG, "startForeground(microphone) failed", t);
            foregroundPromoted = false;
            return false;
        }
    }

    private void demoteForeground() {
        if (!foregroundPromoted) {
            return;
        }
        foregroundPromoted = false;
        try {
            if (Build.VERSION.SDK_INT >= 24) {
                stopForeground(STOP_FOREGROUND_REMOVE);
            } else {
                //noinspection deprecation
                stopForeground(true);
            }
        } catch (Throwable ignored) {
        }
    }

    private void ensureChannel() {
        if (Build.VERSION.SDK_INT < 26) {
            return;
        }
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm == null) {
            return;
        }
        NotificationChannel ch = new NotificationChannel(
                CHANNEL_ID, "Голосовая диктовка", NotificationManager.IMPORTANCE_LOW);
        ch.setDescription("Показывается только во время активной записи голосового сообщения в чат");
        ch.setShowBadge(false);
        ch.enableVibration(false);
        ch.setSound(null, null);
        nm.createNotificationChannel(ch);
    }

    private void updateNotification() {
        if (!foregroundPromoted) {
            return;
        }
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm != null) {
            try {
                nm.notify(NOTIFICATION_ID, buildNotification());
            } catch (Throwable ignored) {
            }
        }
    }

    private Notification buildNotification() {
        int piFlags = PendingIntent.FLAG_UPDATE_CURRENT
                | (Build.VERSION.SDK_INT >= 23 ? PendingIntent.FLAG_IMMUTABLE : 0);

        Intent openIntent = new Intent(this, StencilActivity.class);
        openIntent.addFlags(Intent.FLAG_ACTIVITY_REORDER_TO_FRONT | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        PendingIntent contentPi = PendingIntent.getActivity(this, 10, openIntent, piFlags);

        PendingIntent pausePi = serviceActionPi(ACTION_TOGGLE_PAUSE, 11, piFlags);
        PendingIntent donePi = serviceActionPi(ACTION_FINISH, 12, piFlags);
        PendingIntent cancelPi = serviceActionPi(ACTION_CANCEL, 13, piFlags);

        String title = (paused ? "Пауза записи · " : "Запись ГС · ") + targetLabel;
        String text = paused
                ? "Нажми чтобы продолжить или отправить в черновик"
                : "Идёт запись микрофона — можно переключаться между приложениями";

        Notification.Builder b = Build.VERSION.SDK_INT >= 26
                ? new Notification.Builder(this, CHANNEL_ID)
                : new Notification.Builder(this);
        b.setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(title)
                .setContentText(text)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setCategory(Notification.CATEGORY_SERVICE)
                .setContentIntent(contentPi)
                .addAction(new Notification.Action.Builder(
                        null, paused ? "Продолжить" : "Пауза", pausePi).build())
                .addAction(new Notification.Action.Builder(null, "Готово", donePi).build())
                .addAction(new Notification.Action.Builder(null, "Отмена", cancelPi).build());
        if (Build.VERSION.SDK_INT >= 31) {
            b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        }
        return b.build();
    }

    private PendingIntent serviceActionPi(String action, int reqCode, int flags) {
        Intent i = new Intent(this, VoiceCaptureService.class);
        i.setAction(action);
        i.putExtra(EXTRA_CAPTURE_ID, activeCaptureId);
        return PendingIntent.getService(this, reqCode, i, flags);
    }

    // ── Draggable Floating Mascot Pill (visible only while !hostForeground) ──

    private void syncPillVisibility() {
        boolean wantPill = activeOwner == VoiceRecorder.OWNER_DICTATION
                && !hostForeground
                && !FloatingAssistantService.isLocked()
                && FloatingAssistantService.canDrawOverlays(this)
                && (recording || deliveryStatus != STATUS_CLEAR);
        if (!wantPill) {
            if (!recording && deliveryStatus != STATUS_CLEAR && hostForeground) {
                clearAndStop();
                return;
            }
            removePill();
            return;
        }
        if (pillRoot == null) {
            mountPill();
        }
        refreshPillState();
    }

    private void mountPill() {
        if (wm == null || pillRoot != null) {
            return;
        }
        boolean runMorphLaunch = recording && !FloatingAssistantService.isReducedMotion(this);

        FrameLayout windowRoot = new FrameLayout(this);
        windowRoot.setClipChildren(false);
        windowRoot.setClipToPadding(false);
        int pad = dp(6);
        windowRoot.setPadding(pad, pad, pad, pad);

        ChromaticAuroraPillLayout root = new ChromaticAuroraPillLayout(this);
        root.setOrientation(LinearLayout.HORIZONTAL);
        root.setGravity(Gravity.CENTER_VERTICAL);
        root.setPadding(dp(8), dp(6), dp(8), dp(7));

        // Mascot avatar (tap returns to Tern chat; drag repositions pill)
        mascotView = new FloatingAssistantService.MascotView(this, false);
        LinearLayout.LayoutParams mLp = new LinearLayout.LayoutParams(dp(30), dp(30));
        mLp.rightMargin = dp(6);
        root.addView(mascotView, mLp);

        // Live status dot + vertical stack (target badge + tabular timer/status)
        LinearLayout meta = new LinearLayout(this);
        meta.setOrientation(LinearLayout.VERTICAL);
        meta.setGravity(Gravity.CENTER_VERTICAL);
        meta.setMinimumWidth(dp(44));

        LinearLayout topRow = new LinearLayout(this);
        topRow.setOrientation(LinearLayout.HORIZONTAL);
        topRow.setGravity(Gravity.CENTER_VERTICAL);

        recDotView = new View(this);
        GradientDrawable dotBg = new GradientDrawable();
        dotBg.setShape(GradientDrawable.OVAL);
        dotBg.setColor(COL_REC_DOT);
        recDotView.setBackground(dotBg);
        LinearLayout.LayoutParams dotLp = new LinearLayout.LayoutParams(dp(6.5f), dp(6.5f));
        dotLp.rightMargin = dp(4);
        topRow.addView(recDotView, dotLp);

        badgeView = new TextView(this);
        badgeView.setTextColor(COL_TEXT_SECONDARY);
        badgeView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        badgeView.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        badgeView.setIncludeFontPadding(false);
        badgeView.setSingleLine(true);
        badgeView.setText(targetLabel);
        topRow.addView(badgeView, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        meta.addView(topRow, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        timerOrStatusView = new TextView(this);
        timerOrStatusView.setTextColor(COL_TEXT_PRIMARY);
        timerOrStatusView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13.5f);
        timerOrStatusView.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        timerOrStatusView.setFontFeatureSettings("tnum");
        timerOrStatusView.setIncludeFontPadding(false);
        timerOrStatusView.setSingleLine(true);
        timerOrStatusView.setText("0:00");
        LinearLayout.LayoutParams tLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        tLp.topMargin = dp(1);
        meta.addView(timerOrStatusView, tLp);

        LinearLayout.LayoutParams metaLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        metaLp.rightMargin = dp(8);
        root.addView(meta, metaLp);

        // Pause / Resume button
        pauseBtn = makeCircleButton(COL_SUB_BTN);
        pauseGlyph = new FloatingAssistantService.GlyphView(
                this, FloatingAssistantService.GlyphView.KIND_PAUSE, COL_TEXT_PRIMARY, dp(13));
        pauseBtn.addView(pauseGlyph, new FrameLayout.LayoutParams(dp(15), dp(15), Gravity.CENTER));
        pauseBtn.setOnClickListener(v -> {
            if (paused) {
                handleResume(activeCaptureId);
            } else {
                handlePause(activeCaptureId);
            }
        });
        LinearLayout.LayoutParams pLp = new LinearLayout.LayoutParams(dp(32), dp(32));
        pLp.rightMargin = dp(5);
        root.addView(pauseBtn, pLp);

        // Cancel button
        cancelBtn = makeCircleButton(COL_SUB_BTN);
        FloatingAssistantService.GlyphView cancelGlyph = new FloatingAssistantService.GlyphView(
                this, FloatingAssistantService.GlyphView.KIND_CLOSE, COL_TEXT_SECONDARY, dp(12));
        cancelBtn.addView(cancelGlyph, new FrameLayout.LayoutParams(dp(14), dp(14), Gravity.CENTER));
        cancelBtn.setOnClickListener(v -> handleCancel(activeCaptureId, true));
        LinearLayout.LayoutParams cLp = new LinearLayout.LayoutParams(dp(32), dp(32));
        cLp.rightMargin = dp(5);
        root.addView(cancelBtn, cLp);

        // Done / Transcribe button
        doneBtn = makeCircleButton(COL_DONE_BG);
        FloatingAssistantService.GlyphView doneGlyph = new FloatingAssistantService.GlyphView(
                this, FloatingAssistantService.GlyphView.KIND_CHECK, COL_DONE_INK, dp(14));
        doneBtn.addView(doneGlyph, new FrameLayout.LayoutParams(dp(16), dp(16), Gravity.CENTER));
        doneBtn.setOnClickListener(v -> handleFinish(activeCaptureId));
        root.addView(doneBtn, new LinearLayout.LayoutParams(dp(32), dp(32)));

        windowRoot.addView(root, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER));

        // Drag on mascot/meta moves the pill; tap returns to the chat in Tern.
        View.OnTouchListener dragOrOpen = (v, ev) -> handlePillTouch(ev);
        mascotView.setOnTouchListener(dragOrOpen);
        meta.setOnTouchListener(dragOrOpen);
        root.setOnTouchListener(dragOrOpen);

        DisplayMetrics dm = getResources().getDisplayMetrics();
        SharedPreferences sp = getSharedPreferences(PREFS, MODE_PRIVATE);
        pillOnRight = sp.getBoolean(PREF_RIGHT, true);
        float yRatio = sp.getFloat(PREF_Y_RATIO, 0.12f);

        int overlayType = Build.VERSION.SDK_INT >= 26
                ? WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
                : WindowManager.LayoutParams.TYPE_PHONE;
        int overlayFlags = WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                | WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN;
        if (recording && !paused) {
            overlayFlags |= WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON;
        }
        pillParams = new WindowManager.LayoutParams(
                WindowManager.LayoutParams.WRAP_CONTENT,
                WindowManager.LayoutParams.WRAP_CONTENT,
                overlayType,
                overlayFlags,
                PixelFormat.TRANSLUCENT);
        pillParams.gravity = Gravity.TOP | Gravity.START;
        // Measure exact pill width before attaching to WM so frame 0 lands at the
        // exact horizontal edge without a post-layout jump.
        windowRoot.measure(
                View.MeasureSpec.makeMeasureSpec(dm.widthPixels - dp(12), View.MeasureSpec.AT_MOST),
                View.MeasureSpec.makeMeasureSpec(dm.heightPixels, View.MeasureSpec.AT_MOST));
        int measuredW = Math.max(dp(160), windowRoot.getMeasuredWidth());
        int margin = dp(6);
        final int targetX = pillOnRight ? Math.max(margin, dm.widthPixels - measuredW - margin) : margin;
        final int targetY = Math.max(dp(56), Math.min(dm.heightPixels - dp(140), Math.round(dm.heightPixels * yRatio)));
        // Launch upward from the lower voice-composer zone toward the saved top-corner anchor.
        final int startY = runMorphLaunch
                ? Math.max(targetY + dp(180), dm.heightPixels - dp(164))
                : targetY;
        pillParams.x = targetX;
        pillParams.y = startY;

        if (runMorphLaunch) {
            root.setAlpha(0f);
            root.setScaleX(0.86f);
            root.setScaleY(0.92f);
            root.setRimBloom(0.9f);
        }

        try {
            wm.addView(windowRoot, pillParams);
            pillWindowRoot = windowRoot;
            pillRoot = root;
            if (runMorphLaunch) {
                runDirectionalMorphLaunch(startY, targetY);
            } else {
                windowRoot.post(this::snapPillToEdgeImmediate);
            }
        } catch (Exception e) {
            Log.w(TAG, "failed to mount voice pill overlay", e);
        }
    }

    /**
     * Smooth bottom-to-top upward flight entrance (Lookaway Orb inspired):
     * rises cleanly from the lower voice-composer zone into the saved top-corner
     * anchor with subtle spring overshoot, upward mascot gaze, and specular rim
     * bloom — without warping the capsule aspect ratio or hiding controls behind
     * an empty bar.
     */
    private void runDirectionalMorphLaunch(final int fromY, final int toY) {
        if (pillRoot == null || pillWindowRoot == null || pillParams == null || wm == null) {
            return;
        }
        cancelLaunchAnim();
        launchAnimRunning = true;
        final int overshootY = Math.max(dp(42), toY - dp(7));
        if (mascotView != null) {
            mascotView.setEyeLook(0f, -2.6f);
        }

        launchAnim = ValueAnimator.ofFloat(0f, 1f);
        launchAnim.setDuration(350L);
        launchAnim.setInterpolator(new LinearInterpolator());
        launchAnim.addUpdateListener(anim -> {
            if (pillRoot == null || pillWindowRoot == null || pillParams == null || wm == null) {
                return;
            }
            float t = (Float) anim.getAnimatedValue();
            float curY;
            float sx;
            float sy;
            float bloom;
            if (t < 0.72f) {
                float p = t / 0.72f;
                float inv = 1f - p;
                float easeOutQuart = 1f - inv * inv * inv * inv;
                curY = fromY + (overshootY - fromY) * easeOutQuart;
                float liftBell = (float) Math.sin(p * Math.PI);
                sx = 0.86f + 0.14f * easeOutQuart;
                sy = 0.92f + 0.08f * easeOutQuart + 0.04f * liftBell;
                bloom = 0.90f * (1f - 0.55f * p);
            } else {
                float p = (t - 0.72f) / 0.28f;
                float easeOutQuad = 1f - (1f - p) * (1f - p);
                curY = overshootY + (toY - overshootY) * easeOutQuad;
                sx = 1f;
                sy = 1f;
                bloom = 0.40f * (1f - easeOutQuad);
            }

            pillParams.y = Math.round(curY);
            pillRoot.setAlpha(Math.min(1f, t / 0.24f));
            pillRoot.setScaleX(sx);
            pillRoot.setScaleY(sy);
            pillRoot.setRimBloom(Math.max(0f, bloom));

            try {
                wm.updateViewLayout(pillWindowRoot, pillParams);
            } catch (Exception ignored) {
            }
        });
        launchAnim.addListener(new AnimatorListenerAdapter() {
            private boolean cancelled;

            @Override
            public void onAnimationCancel(Animator animation) {
                cancelled = true;
                launchAnimRunning = false;
            }

            @Override
            public void onAnimationEnd(Animator animation) {
                launchAnimRunning = false;
                if (!cancelled) {
                    settleLaunchVisuals(toY);
                }
            }
        });
        launchAnim.start();
    }

    private void settleLaunchVisuals(int finalY) {
        if (pillRoot != null) {
            pillRoot.setAlpha(1f);
            pillRoot.setScaleX(1f);
            pillRoot.setScaleY(1f);
            pillRoot.setRimBloom(0f);
        }
        if (mascotView != null) {
            mascotView.resetEyeLook();
        }
        if (pillWindowRoot != null && pillParams != null && wm != null) {
            pillParams.y = finalY;
            try {
                wm.updateViewLayout(pillWindowRoot, pillParams);
            } catch (Exception ignored) {
            }
            snapPillToEdgeImmediate();
        }
    }

    private void cancelLaunchAnim() {
        if (launchAnim != null) {
            launchAnim.cancel();
            launchAnim = null;
        }
        launchAnimRunning = false;
    }

    private FrameLayout makeCircleButton(int bgColor) {
        FrameLayout btn = new FrameLayout(this);
        GradientDrawable circle = new GradientDrawable();
        circle.setShape(GradientDrawable.OVAL);
        circle.setColor(bgColor);
        btn.setBackground(circle);
        return btn;
    }

    private void syncPillKeepScreenOn() {
        if (pillWindowRoot == null || pillParams == null || wm == null) {
            return;
        }
        boolean wantKeepOn = recording && !paused;
        int nextFlags = wantKeepOn
                ? (pillParams.flags | WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                : (pillParams.flags & ~WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        if (nextFlags != pillParams.flags) {
            pillParams.flags = nextFlags;
            try {
                wm.updateViewLayout(pillWindowRoot, pillParams);
            } catch (Exception ignored) {
            }
        }
    }

    private void refreshPillState() {
        if (pillRoot == null) {
            return;
        }
        syncPillKeepScreenOn();
        badgeView.setText(targetLabel);
        if (recording) {
            recDotView.setVisibility(View.VISIBLE);
            GradientDrawable dotBg = (GradientDrawable) recDotView.getBackground();
            if (dotBg != null) {
                dotBg.setColor(paused ? COL_PAUSED_DOT : COL_REC_DOT);
            }
            long ms = VoiceRecorder.capturedMs();
            int secs = (int) (ms / 1000L);
            timerOrStatusView.setTextColor(COL_TEXT_PRIMARY);
            timerOrStatusView.setText(String.format(Locale.US, "%d:%02d", secs / 60, secs % 60));
            pauseBtn.setVisibility(View.VISIBLE);
            cancelBtn.setVisibility(View.VISIBLE);
            doneBtn.setVisibility(View.VISIBLE);
            pauseGlyph.setKind(paused
                    ? FloatingAssistantService.GlyphView.KIND_PLAY
                    : FloatingAssistantService.GlyphView.KIND_PAUSE);
            mascotView.setStatus(false, false);
            mascotView.setSleeping(paused);
            pillRoot.setAuroraMode(paused ? AURORA_MODE_PAUSED : AURORA_MODE_LIVE);
            if (paused) {
                mascotView.setListeningLevel(0f);
                pillRoot.setAudioLevel(0f);
            }
        } else {
            pauseBtn.setVisibility(View.GONE);
            cancelBtn.setVisibility(View.GONE);
            doneBtn.setVisibility(View.GONE);
            mascotView.setSleeping(false);
            mascotView.setListeningLevel(0f);
            pillRoot.setAudioLevel(0f);
            if (deliveryStatus == STATUS_TRANSCRIBING) {
                recDotView.setVisibility(View.GONE);
                mascotView.setStatus(true, false);
                pillRoot.setAuroraMode(AURORA_MODE_TRANSCRIBING);
                timerOrStatusView.setTextColor(COL_TEXT_PRIMARY);
                timerOrStatusView.setText(
                        TextUtils.isEmpty(deliveryMessage) ? "Распознаю…" : deliveryMessage);
            } else if (deliveryStatus == STATUS_DELIVERED || deliveryStatus == STATUS_QUEUED) {
                recDotView.setVisibility(View.GONE);
                mascotView.setStatus(false, true);
                pillRoot.setAuroraMode(AURORA_MODE_DONE);
                timerOrStatusView.setTextColor(COL_OK);
                timerOrStatusView.setText(
                        TextUtils.isEmpty(deliveryMessage) ? "Вставлено ✓" : deliveryMessage);
            } else if (deliveryStatus == STATUS_ERROR) {
                recDotView.setVisibility(View.GONE);
                mascotView.setStatus(false, false);
                pillRoot.setAuroraMode(AURORA_MODE_ERROR);
                timerOrStatusView.setTextColor(COL_ERROR);
                timerOrStatusView.setText(
                        TextUtils.isEmpty(deliveryMessage) ? "Ошибка STT" : deliveryMessage);
            }
        }
        if (pillWindowRoot != null && !launchAnimRunning) {
            pillWindowRoot.post(this::snapPillToEdgeImmediate);
        }
    }

    private boolean handlePillTouch(MotionEvent ev) {
        if (pillWindowRoot == null || pillRoot == null || pillParams == null || wm == null) {
            return false;
        }
        int slop = dp(8);
        switch (ev.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                if (launchAnimRunning) {
                    cancelLaunchAnim();
                    settleLaunchVisuals(pillParams.y);
                }
                downRawX = ev.getRawX();
                downRawY = ev.getRawY();
                startX = pillParams.x;
                startY = pillParams.y;
                dragging = false;
                return true;
            case MotionEvent.ACTION_MOVE: {
                float dx = ev.getRawX() - downRawX;
                float dy = ev.getRawY() - downRawY;
                if (mascotView != null) {
                    mascotView.setEyeLook(dx * 0.25f, dy * 0.25f);
                }
                if (!dragging && (Math.abs(dx) > slop || Math.abs(dy) > slop)) {
                    dragging = true;
                }
                if (dragging) {
                    DisplayMetrics dm = getResources().getDisplayMetrics();
                    int w = Math.max(dp(120), pillWindowRoot.getWidth());
                    int h = Math.max(dp(44), pillWindowRoot.getHeight());
                    pillParams.x = Math.max(dp(4), Math.min(dm.widthPixels - w - dp(4), Math.round(startX + dx)));
                    pillParams.y = Math.max(dp(40), Math.min(dm.heightPixels - h - dp(40), Math.round(startY + dy)));
                    try {
                        wm.updateViewLayout(pillWindowRoot, pillParams);
                    } catch (Exception ignored) {
                    }
                }
                return true;
            }
            case MotionEvent.ACTION_CANCEL:
                if (mascotView != null) {
                    mascotView.resetEyeLook();
                }
                if (dragging) {
                    snapPillToEdgeAnimated();
                }
                dragging = false;
                return true;
            case MotionEvent.ACTION_UP:
                if (mascotView != null) {
                    mascotView.resetEyeLook();
                }
                if (dragging) {
                    snapPillToEdgeAnimated();
                } else {
                    bringHostToFront();
                }
                dragging = false;
                return true;
            default:
                return false;
        }
    }

    private void snapPillToEdgeImmediate() {
        if (pillWindowRoot == null || pillParams == null || wm == null) {
            return;
        }
        DisplayMetrics dm = getResources().getDisplayMetrics();
        int w = pillWindowRoot.getWidth();
        if (w <= 0) {
            return;
        }
        int margin = dp(6);
        pillParams.x = pillOnRight ? Math.max(margin, dm.widthPixels - w - margin) : margin;
        try {
            wm.updateViewLayout(pillWindowRoot, pillParams);
        } catch (Exception ignored) {
        }
    }

    private void snapPillToEdgeAnimated() {
        if (pillWindowRoot == null || pillParams == null || wm == null) {
            return;
        }
        DisplayMetrics dm = getResources().getDisplayMetrics();
        int w = Math.max(dp(120), pillWindowRoot.getWidth());
        int margin = dp(6);
        boolean snapRight = (pillParams.x + w / 2) >= (dm.widthPixels / 2);
        pillOnRight = snapRight;
        int targetX = snapRight ? Math.max(margin, dm.widthPixels - w - margin) : margin;
        int clampedY = Math.max(dp(48), Math.min(dm.heightPixels - dp(120), pillParams.y));
        pillParams.y = clampedY;

        SharedPreferences sp = getSharedPreferences(PREFS, MODE_PRIVATE);
        sp.edit()
                .putBoolean(PREF_RIGHT, snapRight)
                .putFloat(PREF_Y_RATIO, (float) clampedY / Math.max(1, dm.heightPixels))
                .apply();

        if (FloatingAssistantService.isReducedMotion(this)) {
            pillParams.x = targetX;
            try {
                wm.updateViewLayout(pillWindowRoot, pillParams);
            } catch (Exception ignored) {
            }
            return;
        }

        final int fromX = pillParams.x;
        ValueAnimator anim = ValueAnimator.ofInt(fromX, targetX);
        anim.setDuration(180);
        anim.setInterpolator(new DecelerateInterpolator());
        anim.addUpdateListener(a -> {
            if (pillWindowRoot == null || pillParams == null || wm == null) {
                return;
            }
            pillParams.x = (Integer) a.getAnimatedValue();
            try {
                wm.updateViewLayout(pillWindowRoot, pillParams);
            } catch (Exception ignored) {
            }
        });
        anim.start();
    }

    private void bringHostToFront() {
        Intent open = new Intent(this, StencilActivity.class);
        open.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK
                | Intent.FLAG_ACTIVITY_REORDER_TO_FRONT
                | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        try {
            startActivity(open);
        } catch (Exception e) {
            Log.w(TAG, "failed to bring Tern to front from voice pill", e);
        }
    }

    private void removePill() {
        cancelLaunchAnim();
        if (mascotView != null) {
            mascotView.pauseAnimations();
        }
        if (pillRoot != null) {
            pillRoot.stopAuroraAnim();
        }
        if (pillWindowRoot != null && wm != null) {
            try {
                wm.removeView(pillWindowRoot);
            } catch (Exception ignored) {
            }
        }
        pillWindowRoot = null;
        pillRoot = null;
        pillParams = null;
        mascotView = null;
        recDotView = null;
        badgeView = null;
        timerOrStatusView = null;
        pauseBtn = null;
        pauseGlyph = null;
        cancelBtn = null;
        doneBtn = null;
    }

    /**
     * Dark-glass floating voice capsule with bottom-edge {@code ChromaticRimAurora}
     * glow in Tern's native ember ({@code #ff8f71}) → violet ({@code #a87ffb}) →
     * cyan ({@code #4bc8d7}) spectrum, plus specular rim bloom during
     * {@code DirectionalMorphLaunch}.
     */
    private static final class ChromaticAuroraPillLayout extends LinearLayout {
        private final Paint bgPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint sheenPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint lobePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint rimGlowPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint borderPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint bloomPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Path clipPath = new Path();
        private final RectF bounds = new RectF();
        private final RectF sheenRect = new RectF();

        private int auroraMode = AURORA_MODE_LIVE;
        private float smoothRms = 0f;
        private float phase = 0f;
        private float rimBloom = 0f;
        private ValueAnimator phaseAnim;

        ChromaticAuroraPillLayout(Context context) {
            super(context);
            setWillNotDraw(false);
            bgPaint.setStyle(Paint.Style.FILL);
            bgPaint.setColor(COL_PILL_BG);
            sheenPaint.setStyle(Paint.Style.FILL);
            lobePaint.setStyle(Paint.Style.FILL);
            rimGlowPaint.setStyle(Paint.Style.STROKE);
            borderPaint.setStyle(Paint.Style.STROKE);
            bloomPaint.setStyle(Paint.Style.STROKE);
            if (Build.VERSION.SDK_INT >= 21) {
                setElevation(10f * getResources().getDisplayMetrics().density);
            }
        }

        void setAuroraMode(int mode) {
            if (this.auroraMode == mode) {
                return;
            }
            this.auroraMode = mode;
            syncPhaseAnim();
            invalidate();
        }

        void setAudioLevel(float rms) {
            float clamped = Math.max(0f, Math.min(1f, rms));
            float coeff = clamped > smoothRms ? 0.45f : 0.22f;
            smoothRms = smoothRms + (clamped - smoothRms) * coeff;
            invalidate();
        }

        void setRimBloom(float bloom) {
            this.rimBloom = Math.max(0f, Math.min(1f, bloom));
            invalidate();
        }

        private void syncPhaseAnim() {
            boolean wantAnim = (auroraMode == AURORA_MODE_LIVE || auroraMode == AURORA_MODE_TRANSCRIBING)
                    && isAttachedToWindow()
                    && getWindowVisibility() == VISIBLE
                    && !FloatingAssistantService.isReducedMotion(getContext());
            if (wantAnim) {
                if (phaseAnim == null) {
                    phaseAnim = ValueAnimator.ofFloat(0f, (float) (Math.PI * 2.0));
                    phaseAnim.setDuration(3600L);
                    phaseAnim.setInterpolator(new LinearInterpolator());
                    phaseAnim.setRepeatCount(ValueAnimator.INFINITE);
                    phaseAnim.addUpdateListener(a -> {
                        phase = (Float) a.getAnimatedValue();
                        invalidate();
                    });
                    phaseAnim.start();
                }
            } else {
                stopAuroraAnim();
            }
        }

        void stopAuroraAnim() {
            if (phaseAnim != null) {
                phaseAnim.cancel();
                phaseAnim = null;
            }
        }

        @Override
        protected void onAttachedToWindow() {
            super.onAttachedToWindow();
            syncPhaseAnim();
        }

        @Override
        protected void onWindowVisibilityChanged(int visibility) {
            super.onWindowVisibilityChanged(visibility);
            if (visibility != VISIBLE) {
                stopAuroraAnim();
            } else {
                syncPhaseAnim();
            }
        }

        @Override
        protected void onDetachedFromWindow() {
            stopAuroraAnim();
            super.onDetachedFromWindow();
        }

        @Override
        protected void onDraw(Canvas canvas) {
            float w = getWidth();
            float h = getHeight();
            if (w <= 0 || h <= 0) {
                return;
            }
            float d = getResources().getDisplayMetrics().density;
            float stroke = Math.max(1f, 1f * d);
            float half = stroke * 0.5f;
            float radius = h * 0.5f;

            bounds.set(half, half, w - half, h - half);
            clipPath.reset();
            clipPath.addRoundRect(bounds, radius, radius, Path.Direction.CW);

            // Base dark glass capsule
            canvas.drawRoundRect(bounds, radius, radius, bgPaint);

            // Clip inner specular sheen & bottom-edge ChromaticRimAurora cleanly to capsule
            canvas.save();
            canvas.clipPath(clipPath);

            // Subtle top specular highlight
            sheenRect.set(stroke, stroke, w - stroke, h * 0.48f);
            sheenPaint.setShader(new LinearGradient(
                    0f, stroke, 0f, h * 0.48f,
                    0x16FFFFFF, 0x00FFFFFF, Shader.TileMode.CLAMP));
            canvas.drawRoundRect(sheenRect, radius, radius, sheenPaint);

            drawBottomChromaticAurora(canvas, w, h, d);
            canvas.restore();

            // Crisp hairline glass border
            borderPaint.setStrokeWidth(stroke);
            borderPaint.setShader(new LinearGradient(
                    0f, 0f, 0f, h,
                    COL_PILL_BORDER, 0x18FFFFFF, Shader.TileMode.CLAMP));
            canvas.drawRoundRect(bounds, radius, radius, borderPaint);

            // Specular rim bloom during DirectionalMorphLaunch
            if (rimBloom > 0.02f) {
                int bloomAlpha = Math.min(220, Math.round(rimBloom * 195f));
                bloomPaint.setStrokeWidth(2.2f * d);
                bloomPaint.setShader(new LinearGradient(
                        0f, 0f, w, h,
                        new int[] {
                            Color.argb(bloomAlpha, 255, 255, 255),
                            Color.argb(bloomAlpha, 255, 143, 113),
                            Color.argb(bloomAlpha, 168, 127, 251),
                            Color.argb(bloomAlpha, 75, 200, 215)
                        },
                        new float[] {0f, 0.34f, 0.68f, 1f},
                        Shader.TileMode.CLAMP));
                canvas.drawRoundRect(bounds, radius, radius, bloomPaint);
            }
        }

        private void drawBottomChromaticAurora(Canvas canvas, float w, float h, float d) {
            float energy;
            if (auroraMode == AURORA_MODE_LIVE) {
                energy = 0.42f + smoothRms * 0.58f;
            } else if (auroraMode == AURORA_MODE_TRANSCRIBING) {
                energy = 0.56f + 0.16f * (float) Math.sin(phase * 1.5);
            } else if (auroraMode == AURORA_MODE_PAUSED) {
                energy = 0.20f;
            } else if (auroraMode == AURORA_MODE_DONE || auroraMode == AURORA_MODE_ERROR) {
                energy = 0.48f;
            } else {
                energy = 0.25f;
            }

            float drift1 = (float) Math.sin(phase) * w * 0.08f;
            float drift2 = (float) Math.cos(phase * 0.85f) * w * 0.07f;
            float drift3 = (float) Math.sin(phase * 1.15f + 1.2f) * w * 0.08f;
            float lobeY = h * (1.06f - energy * 0.08f);
            float lobeR = Math.max(h * 0.88f, w * 0.34f) * (0.82f + energy * 0.32f);

            int colLeft = COL_AURORA_EMBER;
            int colMid = COL_AURORA_VIOLET;
            int colRight = COL_AURORA_CYAN;
            if (auroraMode == AURORA_MODE_DONE) {
                colLeft = COL_AURORA_CYAN;
                colMid = COL_OK;
                colRight = COL_AURORA_CYAN;
            } else if (auroraMode == AURORA_MODE_ERROR) {
                colLeft = COL_ERROR;
                colMid = COL_AURORA_EMBER;
                colRight = COL_ERROR;
            }

            drawAuroraLobe(canvas, w * 0.26f + drift1, lobeY, lobeR, colLeft, energy * 0.68f);
            drawAuroraLobe(canvas, w * 0.52f + drift2, lobeY, lobeR * 1.06f, colMid, energy * 0.72f);
            drawAuroraLobe(canvas, w * 0.78f - drift3, lobeY, lobeR, colRight, energy * 0.66f);

            // Luminous bottom-edge chromatic hairline hugging the inner bottom rim
            int rimAlpha = Math.min(235, Math.round(energy * 215f));
            rimGlowPaint.setStrokeWidth(1.8f * d);
            rimGlowPaint.setShader(new LinearGradient(
                    w * 0.06f, h, w * 0.94f, h,
                    new int[] {
                        0x00000000,
                        Color.argb(rimAlpha, Color.red(colLeft), Color.green(colLeft), Color.blue(colLeft)),
                        Color.argb(rimAlpha, Color.red(colMid), Color.green(colMid), Color.blue(colMid)),
                        Color.argb(rimAlpha, Color.red(colRight), Color.green(colRight), Color.blue(colRight)),
                        0x00000000
                    },
                    new float[] {0f, 0.22f, 0.50f, 0.78f, 1f},
                    Shader.TileMode.CLAMP));
            canvas.drawLine(w * 0.08f, h - 1.4f * d, w * 0.92f, h - 1.4f * d, rimGlowPaint);
        }

        private void drawAuroraLobe(Canvas canvas, float cx, float cy, float radius, int rgb, float intensity) {
            int aCore = Math.max(0, Math.min(210, Math.round(intensity * 195f)));
            int aMid = Math.max(0, Math.min(120, Math.round(intensity * 92f)));
            if (aCore <= 4) {
                return;
            }
            int r = Color.red(rgb);
            int g = Color.green(rgb);
            int b = Color.blue(rgb);
            RadialGradient grad = new RadialGradient(
                    cx, cy, Math.max(8f, radius),
                    new int[] {
                        Color.argb(aCore, r, g, b),
                        Color.argb(aMid, r, g, b),
                        0x00000000
                    },
                    new float[] {0f, 0.46f, 1f},
                    Shader.TileMode.CLAMP);
            lobePaint.setShader(grad);
            canvas.drawCircle(cx, cy, radius, lobePaint);
        }
    }

    private static String sanitizeLabel(String label) {
        if (label == null) {
            return "Чат";
        }
        String trimmed = label.trim();
        if (trimmed.isEmpty()) {
            return "Чат";
        }
        return trimmed.length() > 12 ? trimmed.substring(0, 12) : trimmed;
    }

    private int dp(float value) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, value, getResources().getDisplayMetrics()));
    }

    private float dpf(float value) {
        return TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, value, getResources().getDisplayMetrics());
    }
}
