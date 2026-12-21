package so.stencil.platform;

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
import android.graphics.PixelFormat;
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
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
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
    private static final String ACTION_PAUSE = "so.stencil.platform.voice.PAUSE";
    private static final String ACTION_RESUME = "so.stencil.platform.voice.RESUME";
    private static final String ACTION_TOGGLE_PAUSE = "so.stencil.platform.voice.TOGGLE_PAUSE";
    private static final String ACTION_FINISH = "so.stencil.platform.voice.FINISH";
    private static final String ACTION_CANCEL = "so.stencil.platform.voice.CANCEL";
    private static final String EXTRA_CAPTURE_ID = "capture_id";
    private static final String EXTRA_TARGET_LABEL = "target_label";

    // Dark cloud-glass palette aligned with FloatingAssistantService.
    private static final int COL_PILL_BG = 0xEB181B22;
    private static final int COL_PILL_BORDER = 0x2AFFFFFF;
    private static final int COL_SUB_BTN = 0x1AFFFFFF;
    private static final int COL_TEXT_PRIMARY = 0xFFF5F6FA;
    private static final int COL_TEXT_SECONDARY = 0xFFB9BFCC;
    private static final int COL_REC_DOT = 0xFFFF6B6B;
    private static final int COL_PAUSED_DOT = 0xFFE5B567;
    private static final int COL_ACCENT = 0xFFFF967A;
    private static final int COL_DONE_BG = 0xFFE07A5F;
    private static final int COL_DONE_INK = 0xFF191C22;
    private static final int COL_OK = 0xFF7BD88F;
    private static final int COL_ERROR = 0xFFFF918E;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static volatile VoiceCaptureService instance;
    private static volatile boolean hostForeground = true;

    private WindowManager wm;
    private BroadcastReceiver screenOffReceiver;

    private long activeCaptureId = 0L;
    private String targetLabel = "Чат";
    private boolean recording = false;
    private boolean paused = false;
    private boolean foregroundPromoted = false;
    private int deliveryStatus = STATUS_CLEAR;
    private String deliveryMessage = "";

    // Floating corner mascot pill views (mounted only while !hostForeground).
    private LinearLayout pillRoot;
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

    static void setHostForeground(boolean foreground) {
        hostForeground = foreground;
        VoiceCaptureService svc = instance;
        if (svc != null) {
            MAIN.post(svc::syncPillVisibility);
        }
    }

    static void onAppLocked(Context context) {
        VoiceCaptureService svc = instance;
        if (svc != null) {
            MAIN.post(() -> svc.handleCancel(svc.activeCaptureId, true));
        } else if (VoiceRecorder.activeOwner() == VoiceRecorder.OWNER_DICTATION) {
            long id = VoiceRecorder.activeCaptureId();
            VoiceRecorder.cancelOwned(VoiceRecorder.OWNER_DICTATION, id);
            StencilActivity.deliverDictationEvent(id, EV_CANCELLED, "", new byte[0]);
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
            recording = false;
            paused = false;
            VoiceRecorder.cancelOwned(VoiceRecorder.OWNER_DICTATION, id);
            StencilActivity.deliverDictationEvent(id, EV_CANCELLED, "", new byte[0]);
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
        FloatingAssistantService.setDictationOverlayActive(true);
        StencilActivity.deliverDictationEvent(captureId, EV_STARTED, "", new byte[0]);
        updateNotification();
        syncPillVisibility();
        MAIN.removeCallbacks(tickLoop);
        MAIN.post(tickLoop);
    }

    private void handlePause(long captureId) {
        if (!recording || activeCaptureId != captureId || paused) {
            return;
        }
        if (!VoiceRecorder.pauseOwned(VoiceRecorder.OWNER_DICTATION, captureId)) {
            return;
        }
        paused = true;
        updateNotification();
        refreshPillState();
        StencilActivity.deliverDictationEvent(captureId, EV_PAUSED, "", new byte[0]);
    }

    private void handleResume(long captureId) {
        if (!recording || activeCaptureId != captureId || !paused) {
            return;
        }
        if (!VoiceRecorder.resumeOwned(VoiceRecorder.OWNER_DICTATION, captureId)) {
            return;
        }
        paused = false;
        updateNotification();
        refreshPillState();
        StencilActivity.deliverDictationEvent(captureId, EV_RESUMED, "", new byte[0]);
    }

    private void handleFinish(long captureId) {
        if (!recording || activeCaptureId != captureId) {
            return;
        }
        MAIN.removeCallbacks(tickLoop);
        recording = false;
        paused = false;
        byte[] pcm = VoiceRecorder.stopOwned(VoiceRecorder.OWNER_DICTATION, captureId);
        demoteForeground();
        StencilActivity.deliverDictationEvent(captureId, EV_FINISHED, "", pcm);
        onRecordingEndedForPcm(pcm);
    }

    private void handleLimitReached(long captureId, byte[] pcm) {
        if (!recording || activeCaptureId != captureId) {
            return;
        }
        MAIN.removeCallbacks(tickLoop);
        recording = false;
        paused = false;
        demoteForeground();
        StencilActivity.deliverDictationEvent(captureId, EV_FINISHED, "limit", pcm);
        onRecordingEndedForPcm(pcm);
    }

    private void handleReadError(long captureId, String error) {
        if (!recording || activeCaptureId != captureId) {
            return;
        }
        MAIN.removeCallbacks(tickLoop);
        recording = false;
        paused = false;
        demoteForeground();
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
        if (wasActive) {
            long id = activeCaptureId;
            recording = false;
            paused = false;
            VoiceRecorder.cancelOwned(VoiceRecorder.OWNER_DICTATION, id);
            if (notifyNative) {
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
        boolean wantPill = !hostForeground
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
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.HORIZONTAL);
        root.setGravity(Gravity.CENTER_VERTICAL);
        root.setPadding(dp(8), dp(6), dp(8), dp(6));

        GradientDrawable bg = new GradientDrawable();
        bg.setCornerRadius(dpf(24));
        bg.setColor(COL_PILL_BG);
        bg.setStroke(dp(1), COL_PILL_BORDER);
        root.setBackground(bg);

        // Mascot avatar (tap returns to Tern chat; drag repositions pill)
        mascotView = new FloatingAssistantService.MascotView(this, false);
        LinearLayout.LayoutParams mLp = new LinearLayout.LayoutParams(dp(30), dp(30));
        mLp.rightMargin = dp(6);
        root.addView(mascotView, mLp);

        // Live status dot + vertical stack (target badge + tabular timer/status)
        LinearLayout meta = new LinearLayout(this);
        meta.setOrientation(LinearLayout.VERTICAL);
        meta.setGravity(Gravity.CENTER_VERTICAL);

        LinearLayout topRow = new LinearLayout(this);
        topRow.setOrientation(LinearLayout.HORIZONTAL);
        topRow.setGravity(Gravity.CENTER_VERTICAL);

        recDotView = new View(this);
        GradientDrawable dotBg = new GradientDrawable();
        dotBg.setShape(GradientDrawable.OVAL);
        dotBg.setColor(COL_REC_DOT);
        recDotView.setBackground(dotBg);
        LinearLayout.LayoutParams dotLp = new LinearLayout.LayoutParams(dp(7), dp(7));
        dotLp.rightMargin = dp(4);
        topRow.addView(recDotView, dotLp);

        badgeView = new TextView(this);
        badgeView.setTextColor(COL_TEXT_SECONDARY);
        badgeView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        badgeView.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        badgeView.setIncludeFontPadding(false);
        badgeView.setMaxLines(1);
        badgeView.setEllipsize(TextUtils.TruncateAt.END);
        topRow.addView(badgeView);
        meta.addView(topRow);

        timerOrStatusView = new TextView(this);
        timerOrStatusView.setTextColor(COL_TEXT_PRIMARY);
        timerOrStatusView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13.5f);
        timerOrStatusView.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        timerOrStatusView.setFontFeatureSettings("tnum");
        timerOrStatusView.setIncludeFontPadding(false);
        timerOrStatusView.setMaxLines(1);
        timerOrStatusView.setEllipsize(TextUtils.TruncateAt.END);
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
        pillParams = new WindowManager.LayoutParams(
                WindowManager.LayoutParams.WRAP_CONTENT,
                WindowManager.LayoutParams.WRAP_CONTENT,
                overlayType,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                        | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
                PixelFormat.TRANSLUCENT);
        pillParams.gravity = Gravity.TOP | Gravity.START;
        int initY = Math.max(dp(56), Math.min(dm.heightPixels - dp(140), Math.round(dm.heightPixels * yRatio)));
        pillParams.x = pillOnRight ? Math.max(dp(10), dm.widthPixels - dp(236)) : dp(10);
        pillParams.y = initY;

        try {
            wm.addView(root, pillParams);
            pillRoot = root;
            // Re-align precisely once measured so right-edge margin is exact.
            root.post(this::snapPillToEdgeImmediate);
        } catch (Exception e) {
            Log.w(TAG, "failed to mount voice pill overlay", e);
        }
    }

    private FrameLayout makeCircleButton(int bgColor) {
        FrameLayout btn = new FrameLayout(this);
        GradientDrawable circle = new GradientDrawable();
        circle.setShape(GradientDrawable.OVAL);
        circle.setColor(bgColor);
        btn.setBackground(circle);
        return btn;
    }

    private void refreshPillState() {
        if (pillRoot == null) {
            return;
        }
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
            if (paused) {
                mascotView.setListeningLevel(0f);
            }
        } else {
            pauseBtn.setVisibility(View.GONE);
            cancelBtn.setVisibility(View.GONE);
            doneBtn.setVisibility(View.GONE);
            mascotView.setListeningLevel(0f);
            if (deliveryStatus == STATUS_TRANSCRIBING) {
                recDotView.setVisibility(View.GONE);
                mascotView.setStatus(true, false);
                timerOrStatusView.setTextColor(COL_TEXT_PRIMARY);
                timerOrStatusView.setText(
                        TextUtils.isEmpty(deliveryMessage) ? "Распознаю…" : deliveryMessage);
            } else if (deliveryStatus == STATUS_DELIVERED || deliveryStatus == STATUS_QUEUED) {
                recDotView.setVisibility(View.GONE);
                mascotView.setStatus(false, true);
                timerOrStatusView.setTextColor(COL_OK);
                timerOrStatusView.setText(
                        TextUtils.isEmpty(deliveryMessage) ? "Вставлено ✓" : deliveryMessage);
            } else if (deliveryStatus == STATUS_ERROR) {
                recDotView.setVisibility(View.GONE);
                mascotView.setStatus(false, false);
                timerOrStatusView.setTextColor(COL_ERROR);
                timerOrStatusView.setText(
                        TextUtils.isEmpty(deliveryMessage) ? "Ошибка STT" : deliveryMessage);
            }
        }
        pillRoot.post(this::snapPillToEdgeImmediate);
    }

    private boolean handlePillTouch(MotionEvent ev) {
        if (pillRoot == null || pillParams == null || wm == null) {
            return false;
        }
        int slop = dp(8);
        switch (ev.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                downRawX = ev.getRawX();
                downRawY = ev.getRawY();
                startX = pillParams.x;
                startY = pillParams.y;
                dragging = false;
                return true;
            case MotionEvent.ACTION_MOVE: {
                float dx = ev.getRawX() - downRawX;
                float dy = ev.getRawY() - downRawY;
                if (!dragging && (Math.abs(dx) > slop || Math.abs(dy) > slop)) {
                    dragging = true;
                }
                if (dragging) {
                    DisplayMetrics dm = getResources().getDisplayMetrics();
                    int w = Math.max(dp(120), pillRoot.getWidth());
                    int h = Math.max(dp(44), pillRoot.getHeight());
                    pillParams.x = Math.max(dp(6), Math.min(dm.widthPixels - w - dp(6), Math.round(startX + dx)));
                    pillParams.y = Math.max(dp(40), Math.min(dm.heightPixels - h - dp(40), Math.round(startY + dy)));
                    try {
                        wm.updateViewLayout(pillRoot, pillParams);
                    } catch (Exception ignored) {
                    }
                }
                return true;
            }
            case MotionEvent.ACTION_CANCEL:
                if (dragging) {
                    snapPillToEdgeAnimated();
                }
                dragging = false;
                return true;
            case MotionEvent.ACTION_UP:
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
        if (pillRoot == null || pillParams == null || wm == null) {
            return;
        }
        DisplayMetrics dm = getResources().getDisplayMetrics();
        int w = pillRoot.getWidth();
        if (w <= 0) {
            return;
        }
        int margin = dp(10);
        pillParams.x = pillOnRight ? Math.max(margin, dm.widthPixels - w - margin) : margin;
        try {
            wm.updateViewLayout(pillRoot, pillParams);
        } catch (Exception ignored) {
        }
    }

    private void snapPillToEdgeAnimated() {
        if (pillRoot == null || pillParams == null || wm == null) {
            return;
        }
        DisplayMetrics dm = getResources().getDisplayMetrics();
        int w = Math.max(dp(120), pillRoot.getWidth());
        int margin = dp(10);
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

        final int fromX = pillParams.x;
        ValueAnimator anim = ValueAnimator.ofInt(fromX, targetX);
        anim.setDuration(180);
        anim.setInterpolator(new DecelerateInterpolator());
        anim.addUpdateListener(a -> {
            if (pillRoot == null || pillParams == null || wm == null) {
                return;
            }
            pillParams.x = (Integer) a.getAnimatedValue();
            try {
                wm.updateViewLayout(pillRoot, pillParams);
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
        if (pillRoot != null && wm != null) {
            try {
                wm.removeView(pillRoot);
            } catch (Exception ignored) {
            }
        }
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
