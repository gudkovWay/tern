package so.stencil.platform;

import android.animation.ValueAnimator;
import android.app.Dialog;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.SharedPreferences;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ColorFilter;
import android.graphics.Matrix;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PixelFormat;
import android.graphics.RadialGradient;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.Shader;
import android.graphics.Typeface;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.provider.Settings;
import android.text.Editable;
import android.text.InputType;
import android.text.TextUtils;
import android.text.TextWatcher;
import android.util.DisplayMetrics;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.view.animation.DecelerateInterpolator;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;
import java.io.File;
import java.util.ArrayList;
import java.util.Random;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Floating cloud mascot and compact bottom glass overlay card drawn over other
 * apps via {@code TYPE_APPLICATION_OVERLAY}.
 *
 * Design & security invariants:
 * - Starts fail-closed ({@code appLocked = true}) until the host activity confirms
 *   biometric unlock; immediately tears down all windows, stops audio capture, and
 *   clears sensitive reply/attachment/draft buffers on lock or {@code ACTION_SCREEN_OFF}.
 * - Automatically hides the floating mascot while the main host activity is in the
 *   foreground or while the overlay card is expanded.
 * - Uses a translucent {@code Dialog} window with {@code Window.setBackgroundBlurRadius}
 *   on Android 12+ when cross-window blur is enabled, falling back to a solid opaque
 *   dark graphite surface ({@code #FF1C1F27}) when blur is unavailable so underlying
 *   app text never bleeds through.
 */
public final class FloatingAssistantService extends Service {
    private static final String TAG = "stencil";
    private static final String PREFS = "stencil_overlay";
    private static final String PREF_ENABLED = "overlay_enabled";
    private static final String PREF_DOT_Y = "dot_y_ratio";
    private static final String PREF_DOT_RIGHT = "dot_right";

    // Cloud-glass palette (Android adaptation of dark Geist glass)
    private static final int COL_CARD_BLUR = 0xDE181B22;
    private static final int COL_CARD_SOLID = 0xFF1C1F27;
    private static final int COL_COMPOSER_BG = 0xFF2A2E38;
    private static final int COL_SUB_SURFACE = 0x12FFFFFF;
    private static final int COL_ROW_ACTIVE = 0x1AFFFFFF;
    private static final int COL_TEXT_PRIMARY = 0xFFF5F6FA;
    private static final int COL_TEXT_SECONDARY = 0xFFB9BFCC;
    private static final int COL_PLACEHOLDER = 0xFF989FAF;
    private static final int COL_HAIRLINE_CARD = 0x24FFFFFF;
    private static final int COL_HAIRLINE_COMP = 0x1FFFFFFF;
    private static final int COL_ACCENT = 0xFFFF967A;
    private static final int COL_ERROR = 0xFFFF918E;
    private static final int COL_SEND_INK = 0xFF191C22;
    private static final int COL_REC_DOT = 0xFFFF6B6B;

    static final String ACTION_START = "so.stencil.platform.overlay.START";
    static final String ACTION_STOP = "so.stencil.platform.overlay.STOP";
    static final String ACTION_OPEN_SHARE = "so.stencil.platform.overlay.OPEN_SHARE";
    static final String EXTRA_SHARED_TEXT = "shared_text";
    static final String EXTRA_IMAGE_PATHS = "image_paths";

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final AtomicLong NEXT_REQ_ID = new AtomicLong(1);
    private static final Random RNG = new Random();

    private static volatile FloatingAssistantService instance;
    // Fail-closed until the host activity reports unlocked state.
    private static volatile boolean appLocked = true;
    private static volatile boolean hostForeground = false;
    private static volatile boolean dictationOverlayActive = false;

    private static volatile String hostLabel = "host";
    private static volatile String[] modeIds = new String[] {"assistant", "agent1", "agent2"};
    private static volatile String[] modeLabels = new String[] {"Assistant", "Agent 1", "Agent 2"};
    private static volatile String[] modeSubs = new String[] {"Быстрый ответ", "Новая вкладка", "Новая вкладка"};
    private static volatile String lastStatus = "";
    private static volatile String lastReply = "";
    private static volatile boolean lastBusy = false;
    private static volatile boolean lastUnread = false;

    private WindowManager wm;
    private BroadcastReceiver screenOffReceiver;
    private BroadcastReceiver captureStateReceiver;

    // Floating edge handle window (ultra-slim side tab, tap or swipe inward to expand)
    private FrameLayout dotRoot;
    private WindowManager.LayoutParams dotParams;
    private EdgeHandleView edgeHandle;
    private boolean dotOnRight = true;

    // Bottom dismiss zone while dragging
    private View dismissRoot;
    private WindowManager.LayoutParams dismissParams;

    // Expanded bottom glass card (Dialog owns a real Window for API 31+ blur)
    private Dialog cardDialog;
    private LinearLayout cardRoot;
    private MascotView headerMascot;
    private TextView modeNameView;
    private ChevronView modeChevronView;
    private TextView hostLabelView;
    private LinearLayout modeMenuBox;
    private ScrollView replyScroll;
    private TextView replyView;
    private TextView statusLineView;
    private LinearLayout sharePreviewBox;
    private ImageView shareThumbView;
    private TextView shareTitleView;
    private TextView shareSubView;

    // Single unified bottom composer capsule (text mode <-> voice recording <-> transcribing)
    private FrameLayout composerFrame;
    private LinearLayout textComposerRow;
    private FrameLayout screenBtn;
    private GlyphView screenGlyph;
    private EditText promptInput;
    private FrameLayout micBtn;
    private FrameLayout sendBtn;

    private LinearLayout voiceComposerRow;
    private TextView voiceTimerView;
    private WaveformView voiceWaveView;
    private FrameLayout voicePauseBtn;
    private GlyphView voicePauseGlyph;

    private LinearLayout transcribingRow;
    private TextView transcribingLabel;

    private int selectedMode = 0;
    private boolean modeMenuOpen = false;
    private boolean cardVisible = false;
    private boolean voiceRecording = false;
    private boolean voicePaused = false;
    private boolean voiceTranscribing = false;
    private long voiceElapsedMs = 0L;
    private long voiceStartedAtMs = 0L;
    private int savedSelectionStart = -1;
    private int savedSelectionEnd = -1;
    private String savedDraftText = "";
    private String pendingSharedText = "";
    private final ArrayList<String> pendingImagePaths = new ArrayList<>();
    private boolean pendingIsScreenshot = false;
    private boolean capturingScreen = false;

    private float downRawX;
    private float downRawY;
    private float lastRawX;
    private float lastRawY;
    private int startX;
    private int startY;
    private boolean dragging;

    private final Runnable blinkLoop = new Runnable() {
        @Override
        public void run() {
            if (appLocked || !cardVisible) {
                return;
            }
            if (headerMascot != null && !lastBusy) {
                headerMascot.triggerBlink();
            }
            MAIN.postDelayed(this, 4200L + RNG.nextInt(3800));
        }
    };

    private final Runnable voiceTick = new Runnable() {
        @Override
        public void run() {
            if (!voiceRecording || appLocked) {
                return;
            }
            long now = System.currentTimeMillis();
            long totalMs = voiceElapsedMs + (voicePaused ? 0L : Math.max(0L, now - voiceStartedAtMs));
            int secs = (int) (totalMs / 1000L);
            if (voiceTimerView != null) {
                voiceTimerView.setText(String.format("%d:%02d", secs / 60, secs % 60));
            }
            float rms = voicePaused ? 0f : VoiceRecorder.rmsLevel();
            if (voiceWaveView != null) {
                voiceWaveView.pushLevel(rms);
            }
            if (headerMascot != null) {
                headerMascot.setListeningLevel(rms);
            }
            MAIN.postDelayed(this, 65L);
        }
    };

    private final Runnable autoCollapseRunnable = this::hideCard;

    static boolean isEnabled(Context context) {
        SharedPreferences sp = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        return sp.getBoolean(PREF_ENABLED, false);
    }

    static boolean canDrawOverlays(Context context) {
        return Build.VERSION.SDK_INT < 23 || Settings.canDrawOverlays(context);
    }

    static void setEnabled(Context context, boolean enabled) {
        SharedPreferences sp = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        sp.edit().putBoolean(PREF_ENABLED, enabled).apply();
        if (enabled && canDrawOverlays(context) && !appLocked) {
            startOverlay(context);
        } else {
            stopOverlay(context);
        }
    }

    static void setHostForeground(boolean foreground) {
        hostForeground = foreground;
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(svc::syncDotVisibility);
        }
    }

    static void setDictationOverlayActive(boolean active) {
        dictationOverlayActive = active;
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(svc::syncDotVisibility);
        }
    }

    static void onAppLockChanged(Context context, boolean locked) {
        appLocked = locked;
        if (locked) {
            lastReply = "";
            lastStatus = "";
            lastBusy = false;
            lastUnread = false;
            FloatingAssistantService svc = instance;
            if (svc != null) {
                MAIN.post(svc::handleLocked);
            }
            return;
        }
        if (isEnabled(context) && canDrawOverlays(context)) {
            startOverlay(context);
        }
    }

    static void configureLabels(
            String title,
            String id0, String label0, String sub0,
            String id1, String label1, String sub1,
            String id2, String label2, String sub2) {
        if (title != null && !title.isEmpty()) {
            int dot = title.indexOf('·');
            hostLabel = dot >= 0 ? title.substring(dot + 1).trim() : title.trim();
        }
        modeIds = new String[] {id0, id1, id2};
        modeLabels = new String[] {label0, label1, label2};
        modeSubs = new String[] {sub0, sub1, sub2};
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(svc::refreshHeaderAndMenu);
        }
    }

    static void updateStatus(String status, String reply, boolean busy, boolean unread) {
        if (appLocked) {
            return;
        }
        lastStatus = status != null ? status : "";
        lastReply = reply != null ? reply : "";
        lastBusy = busy;
        lastUnread = unread;
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(svc::refreshStatusUi);
        }
    }

    static void deliverVoiceDraft(String text, String error) {
        if (appLocked) {
            return;
        }
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(() -> svc.applyVoiceDraft(text, error));
        }
    }

    static void onScreenCaptureAvailabilityChanged() {
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(svc::refreshComposerVisibility);
        }
    }

    static boolean isLocked() {
        return appLocked;
    }

    static void startOverlay(Context context) {
        if (!canDrawOverlays(context) || appLocked) {
            return;
        }
        Intent intent = new Intent(context, FloatingAssistantService.class);
        intent.setAction(ACTION_START);
        try {
            context.startService(intent);
        } catch (Exception e) {
            Log.w(TAG, "failed to start floating overlay service", e);
        }
    }

    static void stopOverlay(Context context) {
        Intent intent = new Intent(context, FloatingAssistantService.class);
        intent.setAction(ACTION_STOP);
        try {
            context.stopService(intent);
        } catch (Exception e) {
            Log.w(TAG, "failed to stop floating overlay service", e);
        }
    }

    static void openWithShare(Context context, String sharedText, ArrayList<String> imagePaths) {
        if (appLocked || !canDrawOverlays(context)) {
            return;
        }
        Intent intent = new Intent(context, FloatingAssistantService.class);
        intent.setAction(ACTION_OPEN_SHARE);
        intent.putExtra(EXTRA_SHARED_TEXT, sharedText != null ? sharedText : "");
        intent.putStringArrayListExtra(
                EXTRA_IMAGE_PATHS, imagePaths != null ? imagePaths : new ArrayList<>());
        try {
            context.startService(intent);
        } catch (Exception e) {
            Log.w(TAG, "failed to open overlay with share", e);
        }
    }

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
        registerCaptureStateReceiver();
        ScreenCaptureService.ping(this);
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent != null ? intent.getAction() : ACTION_START;
        if (ACTION_STOP.equals(action) || appLocked || !canDrawOverlays(this)) {
            handleLocked();
            stopSelf();
            return START_NOT_STICKY;
        }
        ensureDotMounted();
        syncDotVisibility();
        if (ACTION_OPEN_SHARE.equals(action) && intent != null) {
            removeAutoScreenshotFile();
            String text = intent.getStringExtra(EXTRA_SHARED_TEXT);
            ArrayList<String> imgs = intent.getStringArrayListExtra(EXTRA_IMAGE_PATHS);
            pendingSharedText = text != null ? text : "";
            pendingImagePaths.clear();
            pendingIsScreenshot = false;
            if (imgs != null) {
                pendingImagePaths.addAll(imgs);
            }
            showCard();
            refreshSharePreview();
            refreshComposerVisibility();
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        super.onDestroy();
        MAIN.removeCallbacks(blinkLoop);
        MAIN.removeCallbacks(voiceTick);
        MAIN.removeCallbacks(autoCollapseRunnable);
        if (instance == this) {
            instance = null;
        }
        if (screenOffReceiver != null) {
            try {
                unregisterReceiver(screenOffReceiver);
            } catch (Exception ignored) {
            }
            screenOffReceiver = null;
        }
        if (captureStateReceiver != null) {
            try {
                unregisterReceiver(captureStateReceiver);
            } catch (Exception ignored) {
            }
            captureStateReceiver = null;
        }
        teardownAllViews();
    }

    private void registerScreenOff() {
        if (screenOffReceiver != null) {
            return;
        }
        screenOffReceiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                if (intent != null && Intent.ACTION_SCREEN_OFF.equals(intent.getAction())) {
                    if (StencilActivity.isAppLockEnabledStatic(context)) {
                        appLocked = true;
                        handleLocked();
                    }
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

    private void registerCaptureStateReceiver() {
        if (captureStateReceiver != null) {
            return;
        }
        captureStateReceiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                if (intent != null
                        && ScreenCaptureService.ACTION_STATE_CHANGED.equals(intent.getAction())) {
                    MAIN.post(FloatingAssistantService.this::refreshComposerVisibility);
                }
            }
        };
        IntentFilter filter = new IntentFilter(ScreenCaptureService.ACTION_STATE_CHANGED);
        if (Build.VERSION.SDK_INT >= 33) {
            registerReceiver(captureStateReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(captureStateReceiver, filter);
        }
    }

    private void handleLocked() {
        MAIN.removeCallbacks(blinkLoop);
        MAIN.removeCallbacks(voiceTick);
        MAIN.removeCallbacks(autoCollapseRunnable);
        if (voiceRecording) {
            voiceRecording = false;
            voicePaused = false;
            VoiceRecorder.cancelOwned(VoiceRecorder.OWNER_OVERLAY, 0L);
        }
        voiceTranscribing = false;
        capturingScreen = false;
        savedDraftText = "";
        pendingSharedText = "";
        deletePendingTempFiles();
        pendingImagePaths.clear();
        pendingIsScreenshot = false;
        teardownAllViews();
    }

    private void teardownAllViews() {
        dismissCardImmediate();
        hideDismissTarget();
        if (dotRoot != null && wm != null) {
            try {
                wm.removeView(dotRoot);
            } catch (Exception ignored) {
            }
            dotRoot = null;
            edgeHandle = null;
        }
    }

    private int dp(float value) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, value, getResources().getDisplayMetrics()));
    }

    private float dpf(float value) {
        return TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, value, getResources().getDisplayMetrics());
    }

    private int overlayType() {
        return Build.VERSION.SDK_INT >= 26
                ? WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
                : WindowManager.LayoutParams.TYPE_PHONE;
    }

    private boolean isCrossWindowBlurSupported() {
        if (Build.VERSION.SDK_INT < 31 || wm == null) {
            return false;
        }
        try {
            return wm.isCrossWindowBlurEnabled();
        } catch (Throwable ignored) {
            return false;
        }
    }

    // ── Slim Edge Handle (minimal footprint over other apps) ─────────────────

    private void ensureDotMounted() {
        if (dotRoot != null || wm == null || appLocked || !canDrawOverlays(this)) {
            return;
        }
        int winW = dp(24);
        int winH = dp(72);
        FrameLayout container = new FrameLayout(this);

        DisplayMetrics dm = getResources().getDisplayMetrics();
        SharedPreferences sp = getSharedPreferences(PREFS, MODE_PRIVATE);
        dotOnRight = sp.getBoolean(PREF_DOT_RIGHT, true);
        float yRatio = sp.getFloat(PREF_DOT_Y, 0.36f);

        EdgeHandleView hv = new EdgeHandleView(this);
        hv.setSide(dotOnRight);
        hv.setStatus(lastBusy, lastUnread);
        container.addView(hv, new FrameLayout.LayoutParams(winW, winH, Gravity.CENTER));

        int initX = dotOnRight ? (dm.widthPixels - winW) : 0;
        int initY = Math.max(dp(72), Math.min(dm.heightPixels - dp(168), Math.round(dm.heightPixels * yRatio)));

        dotParams = new WindowManager.LayoutParams(
                winW,
                winH,
                overlayType(),
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                        | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
                PixelFormat.TRANSLUCENT);
        dotParams.gravity = Gravity.TOP | Gravity.START;
        dotParams.x = initX;
        dotParams.y = initY;

        container.setOnTouchListener((v, ev) -> handleDotTouch(ev));
        try {
            wm.addView(container, dotParams);
            dotRoot = container;
            edgeHandle = hv;
        } catch (Exception e) {
            Log.w(TAG, "failed to attach edge handle", e);
        }
    }

    private void syncDotVisibility() {
        if (dotRoot == null) {
            return;
        }
        boolean show = !appLocked && !cardVisible && !hostForeground && !dictationOverlayActive;
        dotRoot.setVisibility(show ? View.VISIBLE : View.INVISIBLE);
    }

    private boolean handleDotTouch(MotionEvent ev) {
        if (dotRoot == null || dotParams == null) {
            return false;
        }
        int slop = dp(10);
        int swipeInThreshold = dp(22);
        switch (ev.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                downRawX = ev.getRawX();
                downRawY = ev.getRawY();
                lastRawX = downRawX;
                lastRawY = downRawY;
                startX = dotParams.x;
                startY = dotParams.y;
                dragging = false;
                if (edgeHandle != null) {
                    edgeHandle.setPressedVisual(true);
                }
                return true;
            case MotionEvent.ACTION_MOVE: {
                float dx = ev.getRawX() - downRawX;
                float dy = ev.getRawY() - downRawY;
                lastRawX = ev.getRawX();
                lastRawY = ev.getRawY();
                // Quick inward horizontal flick opens the card immediately.
                boolean inwardFlick = (dotOnRight && dx < -swipeInThreshold && Math.abs(dy) < dp(24))
                        || (!dotOnRight && dx > swipeInThreshold && Math.abs(dy) < dp(24));
                if (!dragging && inwardFlick) {
                    if (edgeHandle != null) {
                        edgeHandle.setPressedVisual(false);
                    }
                    openCardFromHandle();
                    return true;
                }
                if (!dragging && (Math.abs(dy) > slop || Math.abs(dx) > dp(28))) {
                    dragging = true;
                    showDismissTarget();
                }
                if (dragging) {
                    dotParams.x = Math.round(startX + dx);
                    dotParams.y = Math.round(startY + dy);
                    try {
                        wm.updateViewLayout(dotRoot, dotParams);
                    } catch (Exception ignored) {
                    }
                }
                return true;
            }
            case MotionEvent.ACTION_CANCEL:
                if (edgeHandle != null) {
                    edgeHandle.setPressedVisual(false);
                }
                if (dragging) {
                    hideDismissTarget();
                    snapDotToEdge();
                }
                dragging = false;
                return true;
            case MotionEvent.ACTION_UP:
                if (edgeHandle != null) {
                    edgeHandle.setPressedVisual(false);
                }
                if (dragging) {
                    hideDismissTarget();
                    DisplayMetrics dm = getResources().getDisplayMetrics();
                    boolean inDismiss = ev.getRawY() > dm.heightPixels - dp(112)
                            && Math.abs(ev.getRawX() - dm.widthPixels * 0.5f) < dp(72);
                    if (inDismiss) {
                        setEnabled(this, false);
                        Toast.makeText(this, "Боковая полоска скрыта (включи в Настройках)", Toast.LENGTH_SHORT).show();
                        dragging = false;
                        return true;
                    }
                    snapDotToEdge();
                } else {
                    openCardFromHandle();
                }
                dragging = false;
                return true;
            default:
                return false;
        }
    }

    private void snapDotToEdge() {
        if (dotRoot == null || dotParams == null || wm == null) {
            return;
        }
        DisplayMetrics dm = getResources().getDisplayMetrics();
        int dotW = dotParams.width;
        boolean snapRight = (dotParams.x + dotW / 2) >= (dm.widthPixels / 2);
        dotOnRight = snapRight;
        if (edgeHandle != null) {
            edgeHandle.setSide(snapRight);
        }
        int targetX = snapRight ? (dm.widthPixels - dotW) : 0;
        int clampedY = Math.max(dp(56), Math.min(dm.heightPixels - dp(148), dotParams.y));
        dotParams.y = clampedY;

        SharedPreferences sp = getSharedPreferences(PREFS, MODE_PRIVATE);
        sp.edit()
                .putBoolean(PREF_DOT_RIGHT, snapRight)
                .putFloat(PREF_DOT_Y, (float) clampedY / Math.max(1, dm.heightPixels))
                .apply();

        final int fromX = dotParams.x;
        ValueAnimator anim = ValueAnimator.ofInt(fromX, targetX);
        anim.setDuration(180);
        anim.setInterpolator(new DecelerateInterpolator());
        anim.addUpdateListener(a -> {
            if (dotRoot == null || dotParams == null || wm == null) {
                return;
            }
            dotParams.x = (Integer) a.getAnimatedValue();
            try {
                wm.updateViewLayout(dotRoot, dotParams);
            } catch (Exception ignored) {
            }
        });
        anim.start();
    }

    private void showDismissTarget() {
        if (dismissRoot != null || wm == null) {
            return;
        }
        int sz = dp(52);
        FrameLayout pill = new FrameLayout(this);
        GradientDrawable bg = new GradientDrawable();
        bg.setShape(GradientDrawable.OVAL);
        bg.setColor(0xE01C1F27);
        bg.setStroke(dp(1), COL_HAIRLINE_CARD);
        pill.setBackground(bg);
        GlyphView x = new GlyphView(this, GlyphView.KIND_CLOSE, COL_TEXT_PRIMARY, dp(16));
        pill.addView(x, new FrameLayout.LayoutParams(dp(20), dp(20), Gravity.CENTER));

        dismissParams = new WindowManager.LayoutParams(
                sz,
                sz,
                overlayType(),
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE,
                PixelFormat.TRANSLUCENT);
        dismissParams.gravity = Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL;
        dismissParams.y = dp(40);
        try {
            wm.addView(pill, dismissParams);
            dismissRoot = pill;
        } catch (Exception ignored) {
        }
    }

    private void hideDismissTarget() {
        if (dismissRoot != null && wm != null) {
            try {
                wm.removeView(dismissRoot);
            } catch (Exception ignored) {
            }
            dismissRoot = null;
        }
    }

    // ── On-Demand Screen Capture (Android 11+ AccessibilityService) ─────────

    private void deletePendingTempFiles() {
        for (String p : pendingImagePaths) {
            deleteTempFile(p);
        }
    }

    private void deleteTempFile(String path) {
        if (TextUtils.isEmpty(path)) {
            return;
        }
        try {
            File f = new File(path);
            File parent = f.getParentFile();
            if (parent != null && "overlay_share".equals(parent.getName()) && f.exists()) {
                //noinspection ResultOfMethodCallIgnored
                f.delete();
            }
        } catch (Throwable ignored) {
        }
    }

    private void removeAutoScreenshotFile() {
        if (!pendingIsScreenshot) {
            return;
        }
        for (int i = pendingImagePaths.size() - 1; i >= 0; i--) {
            String p = pendingImagePaths.get(i);
            if (p != null && p.contains("screen_")) {
                deleteTempFile(p);
                pendingImagePaths.remove(i);
            }
        }
        pendingIsScreenshot = false;
    }

    /**
     * Opens the card from the slim edge handle. When the opt-in screen capture
     * service is enabled and no share payload is pending, grabs a clean
     * unobstructed screenshot of the app underneath before drawing the card so
     * the user can ask about the current screen in zero extra taps (and still
     * dismiss the thumbnail with one tap on ×).
     */
    private void openCardFromHandle() {
        if (appLocked || wm == null || !canDrawOverlays(this) || capturingScreen) {
            return;
        }
        if (cardVisible && cardDialog != null && cardDialog.isShowing()) {
            showCard();
            return;
        }
        if (!pendingSharedText.isEmpty() || !pendingImagePaths.isEmpty()
                || !ScreenCaptureService.isAvailable(this)) {
            showCard();
            return;
        }
        capturingScreen = true;
        if (dotRoot != null) {
            dotRoot.setVisibility(View.INVISIBLE);
        }
        MAIN.postDelayed(() -> {
            if (appLocked) {
                capturingScreen = false;
                return;
            }
            ScreenCaptureService.captureScreen(this, (path, err) -> {
                capturingScreen = false;
                if (appLocked) {
                    deleteTempFile(path);
                    return;
                }
                if (!TextUtils.isEmpty(path)) {
                    pendingImagePaths.add(path);
                    pendingIsScreenshot = true;
                }
                showCard();
            });
        }, 45L);
    }

    /**
     * Triggered by the viewfinder button inside the composer capsule:
     * opens Accessibility Settings if the helper isn't enabled yet, or briefly
     * hides the card to capture a fresh unobstructed screenshot of the app behind it.
     */
    private void captureScreenFromCard() {
        if (appLocked || capturingScreen) {
            return;
        }
        if (!ScreenCaptureService.isAvailable(this)) {
            String name = (modeLabels != null && modeLabels.length > 0 && !TextUtils.isEmpty(modeLabels[0]))
                    ? modeLabels[0]
                    : "Assistant";
            boolean enabledInSettings = ScreenCaptureService.isEnabledInSettings(this);
            String toastMsg = enabledInSettings
                    ? "Перевключи «Экран для " + name + "» (выкл/вкл) — система отцепила сервис"
                    : "Включи «Экран для " + name + "» в Спец. возможностях";
            hideCard();
            Toast.makeText(this, toastMsg, Toast.LENGTH_LONG).show();
            ScreenCaptureService.openSettings(this);
            return;
        }
        capturingScreen = true;
        if (promptInput != null) {
            savedDraftText = promptInput.getText().toString();
            InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
            if (imm != null) {
                imm.hideSoftInputFromWindow(promptInput.getWindowToken(), 0);
            }
        }
        removeAutoScreenshotFile();
        dismissCardImmediate();
        if (dotRoot != null) {
            dotRoot.setVisibility(View.INVISIBLE);
        }
        MAIN.postDelayed(() -> {
            if (appLocked) {
                capturingScreen = false;
                return;
            }
            ScreenCaptureService.captureScreen(this, (path, err) -> {
                capturingScreen = false;
                if (appLocked) {
                    deleteTempFile(path);
                    return;
                }
                if (!TextUtils.isEmpty(path)) {
                    pendingImagePaths.clear();
                    pendingImagePaths.add(path);
                    pendingIsScreenshot = true;
                }
                showCard();
                if (TextUtils.isEmpty(path) && !TextUtils.isEmpty(err) && statusLineView != null) {
                    String msg;
                    if ("rate_limited".equals(err)) {
                        msg = "Подожди секунду перед новым снимком";
                    } else if ("not_enabled".equals(err)) {
                        String name = (modeLabels != null && modeLabels.length > 0 && !TextUtils.isEmpty(modeLabels[0]))
                                ? modeLabels[0]
                                : "Assistant";
                        msg = ScreenCaptureService.isEnabledInSettings(this)
                                ? "Перевключи «Экран для " + name + "» (выкл/вкл) — система отцепила сервис"
                                : "Включи «Экран для " + name + "» в Спец. возможностях";
                    } else {
                        msg = err;
                    }
                    statusLineView.setText(msg);
                    statusLineView.setTextColor(COL_ERROR);
                    statusLineView.setVisibility(View.VISIBLE);
                }
            });
        }, 150L);
    }

    // ── Expanded Bottom Glass Card (Dialog with real API 31+ Window Blur) ───

    private void showCard() {
        if (appLocked || wm == null || !canDrawOverlays(this)) {
            return;
        }
        MAIN.removeCallbacks(autoCollapseRunnable);
        lastUnread = false;
        if (edgeHandle != null) {
            edgeHandle.setStatus(lastBusy, false);
        }
        if (cardVisible && cardDialog != null && cardDialog.isShowing()) {
            refreshHeaderAndMenu();
            refreshStatusUi();
            refreshSharePreview();
            refreshComposerVisibility();
            return;
        }

        boolean hasBlur = isCrossWindowBlurSupported();
        buildCardView(hasBlur);

        Dialog dlg = new Dialog(this, android.R.style.Theme_Translucent_NoTitleBar) {
            @Override
            public boolean dispatchKeyEvent(KeyEvent event) {
                if (event.getKeyCode() == KeyEvent.KEYCODE_BACK
                        && event.getAction() == KeyEvent.ACTION_UP) {
                    if (modeMenuOpen) {
                        modeMenuOpen = false;
                        refreshHeaderAndMenu();
                        return true;
                    }
                    hideCard();
                    return true;
                }
                return super.dispatchKeyEvent(event);
            }
        };
        dlg.requestWindowFeature(Window.FEATURE_NO_TITLE);
        dlg.setCanceledOnTouchOutside(true);
        dlg.setOnCancelListener(d -> hideCard());
        dlg.setContentView(cardRoot);

        Window w = dlg.getWindow();
        if (w != null) {
            DisplayMetrics dm = getResources().getDisplayMetrics();
            int cardWidth = Math.min(dm.widthPixels - dp(24), dp(400));

            GradientDrawable winBg = new GradientDrawable();
            winBg.setCornerRadius(dpf(28));
            winBg.setColor(hasBlur ? COL_CARD_BLUR : COL_CARD_SOLID);
            winBg.setStroke(dp(1), COL_HAIRLINE_CARD);
            w.setBackgroundDrawable(winBg);
            w.clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND);
            w.addFlags(WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                    | WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH);
            if (Build.VERSION.SDK_INT >= 31 && hasBlur) {
                try {
                    w.setBackgroundBlurRadius(80);
                } catch (Throwable ignored) {
                }
            }
            WindowManager.LayoutParams lp = w.getAttributes();
            lp.type = overlayType();
            lp.width = cardWidth;
            lp.height = WindowManager.LayoutParams.WRAP_CONTENT;
            lp.gravity = Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL;
            lp.y = dp(16);
            lp.softInputMode = WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE;
            w.setAttributes(lp);
        }

        try {
            dlg.show();
            cardDialog = dlg;
            cardVisible = true;
            syncDotVisibility();
            MAIN.removeCallbacks(blinkLoop);
            MAIN.postDelayed(blinkLoop, 2200L);
            if (!savedDraftText.isEmpty() && promptInput != null) {
                promptInput.setText(savedDraftText);
                promptInput.setSelection(savedDraftText.length());
            }
            refreshHeaderAndMenu();
            refreshStatusUi();
            refreshSharePreview();
            refreshComposerVisibility();
        } catch (Exception e) {
            Log.w(TAG, "failed to show floating assistant dialog", e);
            cardDialog = null;
            cardRoot = null;
            cardVisible = false;
            syncDotVisibility();
        }
    }

    private void hideCard() {
        MAIN.removeCallbacks(autoCollapseRunnable);
        if (promptInput != null) {
            savedDraftText = promptInput.getText().toString();
            InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
            if (imm != null) {
                imm.hideSoftInputFromWindow(promptInput.getWindowToken(), 0);
            }
        }
        if (voiceRecording) {
            cancelVoiceCapture();
        }
        removeAutoScreenshotFile();
        dismissCardImmediate();
        syncDotVisibility();
    }

    private void dismissCardImmediate() {
        MAIN.removeCallbacks(voiceTick);
        if (cardDialog != null) {
            try {
                if (cardDialog.isShowing()) {
                    cardDialog.dismiss();
                }
            } catch (Exception ignored) {
            }
            cardDialog = null;
        }
        cardRoot = null;
        cardVisible = false;
        modeMenuOpen = false;
    }

    private void buildCardView(boolean hasBlur) {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(dp(10), dp(6), dp(10), dp(10));
        // Card background lives on Window so API 31+ blur clips cleanly to the 28dp rounded shape.
        root.setBackground(new ColorDrawable(Color.TRANSPARENT));

        // ── 1. Compact Header (48dp) ─────────────────────────────────────────
        LinearLayout head = new LinearLayout(this);
        head.setOrientation(LinearLayout.HORIZONTAL);
        head.setGravity(Gravity.CENTER_VERTICAL);
        head.setMinimumHeight(dp(48));
        head.setPadding(dp(4), 0, 0, 0);

        headerMascot = new MascotView(this, false);
        headerMascot.setStatus(lastBusy, false);
        LinearLayout.LayoutParams hmLp = new LinearLayout.LayoutParams(dp(30), dp(30));
        hmLp.rightMargin = dp(8);
        head.addView(headerMascot, hmLp);

        // Mode selector button: "<ModeName> ⌄"
        LinearLayout modeTrigger = new LinearLayout(this);
        modeTrigger.setOrientation(LinearLayout.HORIZONTAL);
        modeTrigger.setGravity(Gravity.CENTER_VERTICAL);
        modeTrigger.setPadding(dp(6), dp(6), dp(8), dp(6));
        modeTrigger.setMinimumHeight(dp(36));
        modeTrigger.setOnClickListener(v -> {
            modeMenuOpen = !modeMenuOpen;
            refreshHeaderAndMenu();
        });

        modeNameView = new TextView(this);
        modeNameView.setTextColor(COL_TEXT_PRIMARY);
        modeNameView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f);
        modeNameView.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        modeNameView.setIncludeFontPadding(false);
        modeTrigger.addView(modeNameView);

        modeChevronView = new ChevronView(this, COL_TEXT_SECONDARY);
        LinearLayout.LayoutParams chLp = new LinearLayout.LayoutParams(dp(14), dp(14));
        chLp.leftMargin = dp(4);
        modeTrigger.addView(modeChevronView, chLp);

        head.addView(modeTrigger);

        hostLabelView = new TextView(this);
        hostLabelView.setTextColor(COL_PLACEHOLDER);
        hostLabelView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f);
        hostLabelView.setIncludeFontPadding(false);
        LinearLayout.LayoutParams hlLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        hlLp.leftMargin = dp(4);
        head.addView(hostLabelView, hlLp);

        View spacer = new View(this);
        head.addView(spacer, new LinearLayout.LayoutParams(0, 1, 1f));

        // 48×48dp touch target containing a crisp 28×28dp circular close icon
        FrameLayout closeHit = new FrameLayout(this);
        FrameLayout closeCircle = new FrameLayout(this);
        GradientDrawable closeBg = new GradientDrawable();
        closeBg.setShape(GradientDrawable.OVAL);
        closeBg.setColor(COL_SUB_SURFACE);
        closeCircle.setBackground(closeBg);
        GlyphView closeGlyph = new GlyphView(this, GlyphView.KIND_CLOSE, COL_TEXT_SECONDARY, dp(12));
        closeCircle.addView(closeGlyph, new FrameLayout.LayoutParams(dp(14), dp(14), Gravity.CENTER));
        closeHit.addView(closeCircle, new FrameLayout.LayoutParams(dp(28), dp(28), Gravity.CENTER));
        closeHit.setOnClickListener(v -> hideCard());
        head.addView(closeHit, new LinearLayout.LayoutParams(dp(44), dp(44)));

        root.addView(head);

        // ── 2. Inline Mode Switcher Menu (GONE unless toggled) ───────────────
        modeMenuBox = new LinearLayout(this);
        modeMenuBox.setOrientation(LinearLayout.VERTICAL);
        modeMenuBox.setPadding(dp(2), dp(2), dp(2), dp(6));
        modeMenuBox.setVisibility(View.GONE);
        root.addView(modeMenuBox);

        // ── 3. Status / Streaming Answer Area (GONE when empty) ──────────────
        statusLineView = new TextView(this);
        statusLineView.setTextColor(COL_PLACEHOLDER);
        statusLineView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f);
        statusLineView.setIncludeFontPadding(false);
        statusLineView.setPadding(dp(8), dp(2), dp(8), dp(6));
        statusLineView.setVisibility(View.GONE);
        root.addView(statusLineView);

        replyScroll = new ScrollView(this);
        replyScroll.setVerticalScrollBarEnabled(false);
        replyView = new TextView(this);
        replyView.setTextColor(COL_TEXT_PRIMARY);
        replyView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f);
        replyView.setLineSpacing(dpf(3), 1f);
        replyView.setIncludeFontPadding(false);
        replyView.setTextIsSelectable(true);
        replyView.setPadding(dp(8), dp(2), dp(8), dp(10));
        replyScroll.addView(replyView);
        DisplayMetrics dm = getResources().getDisplayMetrics();
        int maxReplyH = Math.min(dp(220), Math.round(dm.heightPixels * 0.28f));
        LinearLayout.LayoutParams repLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        replyScroll.setVisibility(View.GONE);
        // Cap max height cleanly during measure via wrapper callback.
        replyScroll.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, orr, ob) -> {
            if (b - t > maxReplyH) {
                ViewGroup.LayoutParams lp = v.getLayoutParams();
                if (lp.height != maxReplyH) {
                    lp.height = maxReplyH;
                    v.setLayoutParams(lp);
                }
            }
        });
        root.addView(replyScroll, repLp);

        // ── 4. Share Attachment Preview (real thumbnail + link, GONE when empty)
        sharePreviewBox = new LinearLayout(this);
        sharePreviewBox.setOrientation(LinearLayout.HORIZONTAL);
        sharePreviewBox.setGravity(Gravity.CENTER_VERTICAL);
        sharePreviewBox.setPadding(dp(8), dp(8), dp(6), dp(8));
        GradientDrawable shBg = new GradientDrawable();
        shBg.setCornerRadius(dpf(16));
        shBg.setColor(COL_SUB_SURFACE);
        sharePreviewBox.setBackground(shBg);

        shareThumbView = new ImageView(this);
        shareThumbView.setScaleType(ImageView.ScaleType.CENTER_CROP);
        shareThumbView.setClipToOutline(true);
        GradientDrawable thumbOutline = new GradientDrawable();
        thumbOutline.setCornerRadius(dpf(11));
        thumbOutline.setColor(0xFF282C36);
        shareThumbView.setBackground(thumbOutline);
        LinearLayout.LayoutParams thLp = new LinearLayout.LayoutParams(dp(50), dp(50));
        thLp.rightMargin = dp(10);
        sharePreviewBox.addView(shareThumbView, thLp);

        LinearLayout shMeta = new LinearLayout(this);
        shMeta.setOrientation(LinearLayout.VERTICAL);
        shareTitleView = new TextView(this);
        shareTitleView.setTextColor(COL_TEXT_PRIMARY);
        shareTitleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f);
        shareTitleView.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        shareTitleView.setMaxLines(1);
        shareTitleView.setEllipsize(TextUtils.TruncateAt.END);
        shareTitleView.setIncludeFontPadding(false);
        shMeta.addView(shareTitleView);

        shareSubView = new TextView(this);
        shareSubView.setTextColor(COL_PLACEHOLDER);
        shareSubView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f);
        shareSubView.setMaxLines(1);
        shareSubView.setEllipsize(TextUtils.TruncateAt.END);
        shareSubView.setIncludeFontPadding(false);
        LinearLayout.LayoutParams subLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        subLp.topMargin = dp(3);
        shMeta.addView(shareSubView, subLp);
        sharePreviewBox.addView(shMeta, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        FrameLayout clearShareHit = new FrameLayout(this);
        GlyphView clearX = new GlyphView(this, GlyphView.KIND_CLOSE, COL_TEXT_SECONDARY, dp(12));
        clearShareHit.addView(clearX, new FrameLayout.LayoutParams(dp(14), dp(14), Gravity.CENTER));
        clearShareHit.setOnClickListener(v -> {
            pendingSharedText = "";
            deletePendingTempFiles();
            pendingImagePaths.clear();
            pendingIsScreenshot = false;
            refreshSharePreview();
            refreshComposerVisibility();
        });
        sharePreviewBox.addView(clearShareHit, new LinearLayout.LayoutParams(dp(36), dp(36)));

        LinearLayout.LayoutParams shBoxLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        shBoxLp.bottomMargin = dp(8);
        sharePreviewBox.setVisibility(View.GONE);
        root.addView(sharePreviewBox, shBoxLp);

        // ── 5. Unified Bottom Composer Capsule (54dp min height, 27dp radius)
        composerFrame = new FrameLayout(this);
        GradientDrawable compBg = new GradientDrawable();
        compBg.setCornerRadius(dpf(27));
        compBg.setColor(COL_COMPOSER_BG);
        compBg.setStroke(dp(1), COL_HAIRLINE_COMP);
        composerFrame.setBackground(compBg);
        composerFrame.setMinimumHeight(dp(54));

        // 5a. Text Composer Row
        textComposerRow = new LinearLayout(this);
        textComposerRow.setOrientation(LinearLayout.HORIZONTAL);
        textComposerRow.setGravity(Gravity.CENTER_VERTICAL);
        textComposerRow.setPadding(dp(8), dp(6), dp(8), dp(6));

        screenBtn = new FrameLayout(this);
        screenGlyph = new GlyphView(
                this,
                GlyphView.KIND_SCREEN,
                ScreenCaptureService.isAvailable(this) ? COL_TEXT_PRIMARY : COL_PLACEHOLDER,
                dp(18));
        screenBtn.addView(screenGlyph, new FrameLayout.LayoutParams(dp(22), dp(22), Gravity.CENTER));
        screenBtn.setOnClickListener(v -> captureScreenFromCard());
        LinearLayout.LayoutParams scrLp = new LinearLayout.LayoutParams(dp(38), dp(38));
        scrLp.rightMargin = dp(4);
        textComposerRow.addView(screenBtn, scrLp);

        promptInput = new EditText(this);
        promptInput.setBackground(null);
        promptInput.setTextColor(COL_TEXT_PRIMARY);
        promptInput.setHintTextColor(COL_PLACEHOLDER);
        promptInput.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f);
        promptInput.setIncludeFontPadding(false);
        promptInput.setInputType(InputType.TYPE_CLASS_TEXT
                | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES);
        promptInput.setMaxLines(4);
        promptInput.setPadding(0, dp(8), dp(8), dp(8));
        promptInput.addTextChangedListener(new TextWatcher() {
            @Override
            public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
            @Override
            public void onTextChanged(CharSequence s, int start, int before, int count) {
                refreshComposerVisibility();
            }
            @Override
            public void afterTextChanged(Editable s) {}
        });
        textComposerRow.addView(
                promptInput,
                new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        micBtn = new FrameLayout(this);
        GlyphView micGlyph = new GlyphView(this, GlyphView.KIND_MIC, COL_TEXT_PRIMARY, dp(19));
        micBtn.addView(micGlyph, new FrameLayout.LayoutParams(dp(22), dp(22), Gravity.CENTER));
        micBtn.setOnClickListener(v -> startVoiceCapture());
        textComposerRow.addView(micBtn, new LinearLayout.LayoutParams(dp(40), dp(40)));

        sendBtn = new FrameLayout(this);
        GradientDrawable sendCircle = new GradientDrawable();
        sendCircle.setShape(GradientDrawable.OVAL);
        sendCircle.setColor(COL_TEXT_PRIMARY);
        sendBtn.setBackground(sendCircle);
        GlyphView arrowGlyph = new GlyphView(this, GlyphView.KIND_SEND_UP, COL_SEND_INK, dp(16));
        sendBtn.addView(arrowGlyph, new FrameLayout.LayoutParams(dp(18), dp(18), Gravity.CENTER));
        sendBtn.setOnClickListener(v -> submitOverlayPrompt());
        LinearLayout.LayoutParams sendLp = new LinearLayout.LayoutParams(dp(36), dp(36));
        sendLp.leftMargin = dp(4);
        sendBtn.setVisibility(View.GONE);
        textComposerRow.addView(sendBtn, sendLp);

        composerFrame.addView(
                textComposerRow,
                new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_VERTICAL));

        // 5b. Inline Voice Recording Row (replaces text inside same capsule)
        voiceComposerRow = new LinearLayout(this);
        voiceComposerRow.setOrientation(LinearLayout.HORIZONTAL);
        voiceComposerRow.setGravity(Gravity.CENTER_VERTICAL);
        voiceComposerRow.setPadding(dp(8), dp(6), dp(8), dp(6));
        voiceComposerRow.setVisibility(View.GONE);

        FrameLayout voiceCancelBtn = new FrameLayout(this);
        GlyphView vcGlyph = new GlyphView(this, GlyphView.KIND_CLOSE, COL_TEXT_SECONDARY, dp(14));
        voiceCancelBtn.addView(vcGlyph, new FrameLayout.LayoutParams(dp(16), dp(16), Gravity.CENTER));
        voiceCancelBtn.setOnClickListener(v -> cancelVoiceCapture());
        voiceComposerRow.addView(voiceCancelBtn, new LinearLayout.LayoutParams(dp(36), dp(36)));

        View recDot = new View(this);
        GradientDrawable rd = new GradientDrawable();
        rd.setShape(GradientDrawable.OVAL);
        rd.setColor(COL_REC_DOT);
        recDot.setBackground(rd);
        LinearLayout.LayoutParams rdLp = new LinearLayout.LayoutParams(dp(8), dp(8));
        rdLp.leftMargin = dp(2);
        rdLp.rightMargin = dp(6);
        voiceComposerRow.addView(recDot, rdLp);

        voiceTimerView = new TextView(this);
        voiceTimerView.setText("0:00");
        voiceTimerView.setTextColor(COL_TEXT_PRIMARY);
        voiceTimerView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f);
        voiceTimerView.setIncludeFontPadding(false);
        voiceComposerRow.addView(voiceTimerView);

        voiceWaveView = new WaveformView(this, COL_ACCENT);
        LinearLayout.LayoutParams wvLp = new LinearLayout.LayoutParams(0, dp(28), 1f);
        wvLp.leftMargin = dp(10);
        wvLp.rightMargin = dp(8);
        voiceComposerRow.addView(voiceWaveView, wvLp);

        voicePauseBtn = new FrameLayout(this);
        voicePauseGlyph = new GlyphView(this, GlyphView.KIND_PAUSE, COL_TEXT_PRIMARY, dp(15));
        voicePauseBtn.addView(voicePauseGlyph, new FrameLayout.LayoutParams(dp(18), dp(18), Gravity.CENTER));
        voicePauseBtn.setOnClickListener(v -> toggleVoicePause());
        voiceComposerRow.addView(voicePauseBtn, new LinearLayout.LayoutParams(dp(36), dp(36)));

        FrameLayout voiceDoneBtn = new FrameLayout(this);
        GradientDrawable doneBg = new GradientDrawable();
        doneBg.setShape(GradientDrawable.OVAL);
        doneBg.setColor(COL_TEXT_PRIMARY);
        voiceDoneBtn.setBackground(doneBg);
        GlyphView doneCheck = new GlyphView(this, GlyphView.KIND_CHECK, COL_SEND_INK, dp(16));
        voiceDoneBtn.addView(doneCheck, new FrameLayout.LayoutParams(dp(18), dp(18), Gravity.CENTER));
        voiceDoneBtn.setOnClickListener(v -> finishVoiceCapture());
        LinearLayout.LayoutParams dnLp = new LinearLayout.LayoutParams(dp(36), dp(36));
        dnLp.leftMargin = dp(4);
        voiceComposerRow.addView(voiceDoneBtn, dnLp);

        composerFrame.addView(
                voiceComposerRow,
                new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(54), Gravity.CENTER_VERTICAL));

        // 5c. Inline Transcribing Row
        transcribingRow = new LinearLayout(this);
        transcribingRow.setOrientation(LinearLayout.HORIZONTAL);
        transcribingRow.setGravity(Gravity.CENTER_VERTICAL);
        transcribingRow.setPadding(dp(10), dp(6), dp(14), dp(6));
        transcribingRow.setVisibility(View.GONE);

        FrameLayout trCancel = new FrameLayout(this);
        GlyphView trX = new GlyphView(this, GlyphView.KIND_CLOSE, COL_TEXT_SECONDARY, dp(14));
        trCancel.addView(trX, new FrameLayout.LayoutParams(dp(16), dp(16), Gravity.CENTER));
        trCancel.setOnClickListener(v -> {
            voiceTranscribing = false;
            refreshComposerVisibility();
        });
        transcribingRow.addView(trCancel, new LinearLayout.LayoutParams(dp(36), dp(36)));

        transcribingLabel = new TextView(this);
        transcribingLabel.setText("Распознаю речь…");
        transcribingLabel.setTextColor(COL_TEXT_SECONDARY);
        transcribingLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f);
        transcribingLabel.setIncludeFontPadding(false);
        LinearLayout.LayoutParams tlLp = new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f);
        tlLp.leftMargin = dp(6);
        transcribingRow.addView(transcribingLabel, tlLp);

        composerFrame.addView(
                transcribingRow,
                new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(54), Gravity.CENTER_VERTICAL));

        root.addView(composerFrame);
        cardRoot = root;
    }

    private void refreshHeaderAndMenu() {
        if (modeNameView != null && selectedMode < modeLabels.length) {
            modeNameView.setText(modeLabels[selectedMode]);
        }
        if (hostLabelView != null) {
            hostLabelView.setText(hostLabel);
        }
        if (modeChevronView != null) {
            modeChevronView.setExpanded(modeMenuOpen);
        }
        if (promptInput != null) {
            if (selectedMode == 0) {
                promptInput.setHint(TextUtils.isEmpty(lastReply)
                        ? ("Спроси " + modeLabels[0] + "…")
                        : "Уточнить…");
            } else {
                promptInput.setHint("Задача для " + modeLabels[selectedMode] + "…");
            }
        }
        if (modeMenuBox != null) {
            modeMenuBox.removeAllViews();
            if (!modeMenuOpen) {
                modeMenuBox.setVisibility(View.GONE);
            } else {
                modeMenuBox.setVisibility(View.VISIBLE);
                for (int i = 0; i < modeLabels.length; i++) {
                    final int idx = i;
                    LinearLayout row = new LinearLayout(this);
                    row.setOrientation(LinearLayout.HORIZONTAL);
                    row.setGravity(Gravity.CENTER_VERTICAL);
                    row.setPadding(dp(12), 0, dp(12), 0);
                    row.setMinimumHeight(dp(44));
                    if (i == selectedMode) {
                        GradientDrawable selBg = new GradientDrawable();
                        selBg.setCornerRadius(dpf(13));
                        selBg.setColor(COL_ROW_ACTIVE);
                        row.setBackground(selBg);
                    }
                    TextView name = new TextView(this);
                    name.setText(modeLabels[i]);
                    name.setTextColor(COL_TEXT_PRIMARY);
                    name.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f);
                    name.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
                    name.setIncludeFontPadding(false);
                    LinearLayout.LayoutParams nlp = new LinearLayout.LayoutParams(dp(64), ViewGroup.LayoutParams.WRAP_CONTENT);
                    row.addView(name, nlp);

                    TextView desc = new TextView(this);
                    desc.setText(i < modeSubs.length ? modeSubs[i] : "");
                    desc.setTextColor(COL_PLACEHOLDER);
                    desc.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f);
                    desc.setIncludeFontPadding(false);
                    row.addView(desc, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

                    if (i == selectedMode) {
                        GlyphView chk = new GlyphView(this, GlyphView.KIND_CHECK, COL_ACCENT, dp(15));
                        row.addView(chk, new LinearLayout.LayoutParams(dp(18), dp(18)));
                    }
                    row.setOnClickListener(v -> {
                        selectedMode = idx;
                        modeMenuOpen = false;
                        refreshHeaderAndMenu();
                    });
                    modeMenuBox.addView(row);
                }
            }
        }
    }

    private void refreshComposerVisibility() {
        if (textComposerRow == null || voiceComposerRow == null || transcribingRow == null) {
            return;
        }
        textComposerRow.setVisibility(!voiceRecording && !voiceTranscribing ? View.VISIBLE : View.GONE);
        voiceComposerRow.setVisibility(voiceRecording ? View.VISIBLE : View.GONE);
        transcribingRow.setVisibility(voiceTranscribing ? View.VISIBLE : View.GONE);

        if (sendBtn != null && promptInput != null) {
            boolean hasDraft = !promptInput.getText().toString().trim().isEmpty()
                    || !pendingSharedText.isEmpty()
                    || !pendingImagePaths.isEmpty();
            sendBtn.setVisibility(hasDraft ? View.VISIBLE : View.GONE);
        }
        if (screenGlyph != null) {
            int col = pendingIsScreenshot
                    ? COL_ACCENT
                    : (ScreenCaptureService.isAvailable(this) ? COL_TEXT_PRIMARY : COL_PLACEHOLDER);
            screenGlyph.setColor(col);
        }
    }

    private void refreshStatusUi() {
        if (edgeHandle != null) {
            edgeHandle.setStatus(lastBusy, !cardVisible && lastUnread);
        }
        if (headerMascot != null) {
            headerMascot.setStatus(lastBusy, false);
        }
        if (statusLineView != null) {
            boolean showStatus = !TextUtils.isEmpty(lastStatus)
                    && (TextUtils.isEmpty(lastReply) || lastBusy);
            statusLineView.setText(lastStatus);
            statusLineView.setTextColor(lastStatus.startsWith("Ошибка") ? COL_ERROR : COL_PLACEHOLDER);
            statusLineView.setVisibility(showStatus ? View.VISIBLE : View.GONE);
        }
        if (replyScroll != null && replyView != null) {
            boolean showReply = !TextUtils.isEmpty(lastReply);
            replyView.setText(lastReply);
            replyScroll.setVisibility(showReply ? View.VISIBLE : View.GONE);
            if (showReply) {
                replyScroll.post(() -> replyScroll.fullScroll(View.FOCUS_DOWN));
            }
        }
        refreshHeaderAndMenu();

        // After launching a background agent tab, show crisp confirmation briefly then collapse.
        if (cardVisible && !lastBusy && lastReply.isEmpty() && lastStatus.endsWith("✓") && selectedMode != 0) {
            MAIN.removeCallbacks(autoCollapseRunnable);
            MAIN.postDelayed(autoCollapseRunnable, 1500L);
        }
    }

    private void refreshSharePreview() {
        if (sharePreviewBox == null) {
            return;
        }
        boolean hasText = !TextUtils.isEmpty(pendingSharedText);
        boolean hasImgs = !pendingImagePaths.isEmpty();
        if (!hasText && !hasImgs) {
            sharePreviewBox.setVisibility(View.GONE);
            return;
        }
        if (hasImgs) {
            Bitmap thumb = decodeThumb(pendingImagePaths.get(0), dp(50));
            if (thumb != null) {
                shareThumbView.setImageBitmap(thumb);
                shareThumbView.setVisibility(View.VISIBLE);
            } else {
                shareThumbView.setVisibility(View.GONE);
            }
            if (pendingIsScreenshot && pendingImagePaths.size() == 1) {
                shareTitleView.setText("Снимок экрана");
                shareSubView.setText(hasText
                        ? pendingSharedText.replace('\n', ' ').trim()
                        : "Отправится с запросом");
            } else {
                shareTitleView.setText(pendingImagePaths.size() == 1
                        ? "Изображение"
                        : ("Изображения (" + pendingImagePaths.size() + ")"));
                shareSubView.setText(hasText
                        ? pendingSharedText.replace('\n', ' ').trim()
                        : "Готово к отправке");
            }
        } else {
            shareThumbView.setVisibility(View.GONE);
            String clean = pendingSharedText.replace('\n', ' ').trim();
            shareTitleView.setText(clean);
            shareSubView.setText(clean.startsWith("http") ? "Ссылка из Share" : "Фрагмент из Share");
        }
        sharePreviewBox.setVisibility(View.VISIBLE);
    }

    private static Bitmap decodeThumb(String path, int reqPx) {
        try {
            BitmapFactory.Options opts = new BitmapFactory.Options();
            opts.inJustDecodeBounds = true;
            BitmapFactory.decodeFile(path, opts);
            int w = opts.outWidth;
            int h = opts.outHeight;
            int sample = 1;
            while (w / sample > reqPx * 2 && h / sample > reqPx * 2) {
                sample *= 2;
            }
            opts.inJustDecodeBounds = false;
            opts.inSampleSize = sample;
            return BitmapFactory.decodeFile(path, opts);
        } catch (Throwable ignored) {
            return null;
        }
    }

    // ── Voice Capture Inside Capsule ─────────────────────────────────────────

    private void startVoiceCapture() {
        if (appLocked || voiceRecording) {
            return;
        }
        if (promptInput != null) {
            savedSelectionStart = Math.max(0, promptInput.getSelectionStart());
            savedSelectionEnd = Math.max(savedSelectionStart, promptInput.getSelectionEnd());
        }
        String res = VoiceRecorder.startOwned(this, VoiceRecorder.OWNER_OVERLAY, 0L, null);
        if (!"ok".equals(res)) {
            String msg = res.startsWith("error:") ? res.substring(6).trim() : res;
            if (statusLineView != null) {
                statusLineView.setText(msg.isEmpty() ? "Микрофон недоступен в фоне" : msg);
                statusLineView.setTextColor(COL_ERROR);
                statusLineView.setVisibility(View.VISIBLE);
            }
            return;
        }
        voiceRecording = true;
        voicePaused = false;
        voiceElapsedMs = 0L;
        voiceStartedAtMs = System.currentTimeMillis();
        if (voiceTimerView != null) {
            voiceTimerView.setText("0:00");
        }
        if (voiceWaveView != null) {
            voiceWaveView.reset();
        }
        if (voicePauseGlyph != null) {
            voicePauseGlyph.setKind(GlyphView.KIND_PAUSE);
        }
        refreshComposerVisibility();
        MAIN.removeCallbacks(voiceTick);
        MAIN.post(voiceTick);
    }

    private void toggleVoicePause() {
        if (!voiceRecording) {
            return;
        }
        if (voicePaused) {
            VoiceRecorder.resumeOwned(VoiceRecorder.OWNER_OVERLAY, 0L);
            voicePaused = false;
            voiceStartedAtMs = System.currentTimeMillis();
            if (voicePauseGlyph != null) {
                voicePauseGlyph.setKind(GlyphView.KIND_PAUSE);
            }
        } else {
            VoiceRecorder.pauseOwned(VoiceRecorder.OWNER_OVERLAY, 0L);
            voiceElapsedMs += Math.max(0L, System.currentTimeMillis() - voiceStartedAtMs);
            voicePaused = true;
            if (voicePauseGlyph != null) {
                voicePauseGlyph.setKind(GlyphView.KIND_PLAY);
            }
        }
    }

    private void cancelVoiceCapture() {
        MAIN.removeCallbacks(voiceTick);
        voiceRecording = false;
        voicePaused = false;
        VoiceRecorder.cancelOwned(VoiceRecorder.OWNER_OVERLAY, 0L);
        if (headerMascot != null) {
            headerMascot.setListeningLevel(0f);
        }
        refreshComposerVisibility();
    }

    private void finishVoiceCapture() {
        if (!voiceRecording) {
            return;
        }
        MAIN.removeCallbacks(voiceTick);
        voiceRecording = false;
        voicePaused = false;
        if (headerMascot != null) {
            headerMascot.setListeningLevel(0f);
        }
        byte[] pcm = VoiceRecorder.stopOwned(VoiceRecorder.OWNER_OVERLAY, 0L);
        if (pcm == null || pcm.length < 1600) {
            refreshComposerVisibility();
            return;
        }
        voiceTranscribing = true;
        refreshComposerVisibility();
        try {
            StencilActivity.deliverOverlayVoicePcm(pcm);
        } catch (Throwable t) {
            Log.w(TAG, "overlay voice JNI unavailable", t);
            voiceTranscribing = false;
            refreshComposerVisibility();
        }
    }

    private void applyVoiceDraft(String text, String error) {
        voiceTranscribing = false;
        refreshComposerVisibility();
        if (!TextUtils.isEmpty(error)) {
            if (statusLineView != null) {
                statusLineView.setText(error);
                statusLineView.setTextColor(COL_ERROR);
                statusLineView.setVisibility(View.VISIBLE);
            }
            return;
        }
        if (promptInput != null && !TextUtils.isEmpty(text)) {
            Editable ed = promptInput.getText();
            int len = ed.length();
            int s = (savedSelectionStart >= 0 && savedSelectionStart <= len) ? savedSelectionStart : len;
            int e = (savedSelectionEnd >= s && savedSelectionEnd <= len) ? savedSelectionEnd : s;
            String insert = text.trim();
            if (s > 0 && !Character.isWhitespace(ed.charAt(s - 1))) {
                insert = " " + insert;
            }
            if (e < len && !Character.isWhitespace(ed.charAt(e))) {
                insert = insert + " ";
            }
            ed.replace(s, e, insert);
            promptInput.setSelection(Math.min(ed.length(), s + insert.length()));
            savedDraftText = ed.toString();
            refreshComposerVisibility();
        }
    }

    // ── Submit Prompt ────────────────────────────────────────────────────────

    private void submitOverlayPrompt() {
        if (appLocked || promptInput == null) {
            return;
        }
        String prompt = promptInput.getText().toString().trim();
        if (prompt.isEmpty() && pendingSharedText.isEmpty() && pendingImagePaths.isEmpty()) {
            return;
        }
        long reqId = NEXT_REQ_ID.getAndIncrement();
        String mode = selectedMode < modeIds.length ? modeIds[selectedMode] : "assistant";
        String sharedText = pendingSharedText;
        String[] imgs = pendingImagePaths.toArray(new String[0]);

        try {
            StencilActivity.deliverOverlayAction(reqId, mode, prompt, sharedText, imgs);
        } catch (Throwable t) {
            Log.w(TAG, "overlay action JNI unavailable", t);
            if (statusLineView != null) {
                statusLineView.setText("Открой основное приложение один раз");
                statusLineView.setTextColor(COL_ERROR);
                statusLineView.setVisibility(View.VISIBLE);
            }
            return;
        }

        promptInput.setText("");
        savedDraftText = "";
        pendingSharedText = "";
        pendingImagePaths.clear();
        pendingIsScreenshot = false;
        refreshSharePreview();
        refreshComposerVisibility();

        lastBusy = true;
        lastReply = "";
        lastStatus = selectedMode == 0 ? "Думаю…" : ("Запускаю " + modeLabels[selectedMode] + "…");
        refreshStatusUi();
    }

    // ── Custom Views & Drawables ─────────────────────────────────────────────

    /**
     * Ultra-slim translucent edge handle docked flush to the left or right screen
     * border (like Xiaomi Sidebar / Samsung Edge Panel) so it never clutters or
     * covers content in other apps. Glows subtly in coral when a reply is ready.
     */
    private static final class EdgeHandleView extends View {
        private final Paint barPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint borderPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint dotPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private boolean onRight = true;
        private boolean busy = false;
        private boolean unread = false;
        private boolean pressed = false;

        EdgeHandleView(Context context) {
            super(context);
            barPaint.setStyle(Paint.Style.FILL);
            borderPaint.setStyle(Paint.Style.STROKE);
            dotPaint.setStyle(Paint.Style.FILL);
            dotPaint.setColor(COL_ACCENT);
        }

        void setSide(boolean onRight) {
            this.onRight = onRight;
            invalidate();
        }

        void setStatus(boolean busy, boolean unread) {
            this.busy = busy;
            this.unread = unread;
            invalidate();
        }

        void setPressedVisual(boolean pressed) {
            this.pressed = pressed;
            invalidate();
        }

        @Override
        protected void onDraw(Canvas canvas) {
            float w = getWidth();
            float h = getHeight();
            if (w <= 0 || h <= 0) {
                return;
            }
            float d = getResources().getDisplayMetrics().density;
            float pillW = (pressed ? 6.5f : 4.5f) * d;
            float pillH = (pressed ? 58f : 48f) * d;
            float inset = 2f * d;
            float left = onRight ? (w - pillW - inset) : inset;
            float top = (h - pillH) * 0.5f;
            float r = pillW * 0.5f;

            int fillCol;
            if (unread) {
                fillCol = 0xE6FF967A;
            } else if (busy) {
                fillCol = 0xCCFFB39E;
            } else if (pressed) {
                fillCol = 0xD8F5F6FA;
            } else {
                fillCol = 0x8CE8ECF6;
            }
            barPaint.setColor(fillCol);
            borderPaint.setColor(0x44000000);
            borderPaint.setStrokeWidth(Math.max(1f, 0.75f * d));

            RectF rect = new RectF(left, top, left + pillW, top + pillH);
            canvas.drawRoundRect(rect, r, r, barPaint);
            canvas.drawRoundRect(rect, r, r, borderPaint);

            if (unread && !pressed) {
                float dotR = 2.6f * d;
                float cx = left + pillW * 0.5f;
                float cy = top - 5.5f * d;
                canvas.drawCircle(cx, cy, dotR, dotPaint);
            }
        }
    }

    /**
     * Soft volumetric milky-white cloud mascot with expressive dark eyes,
     * subtle drop shadow, blinking, drag-gaze tracking, listening pulse,
     * and unread indicator dot.
     */
    static final class MascotView extends View {
        private final boolean showShadowAndBadge;
        private final Paint shadowPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint bodyPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint rimPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint eyePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint badgePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint badgeRing = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Path basePath = new Path();
        private final Path scaledPath = new Path();
        private final Matrix matrix = new Matrix();

        private boolean busy;
        private boolean unread;
        private float blinkClose = 0f; // 0 = open, 1 = closed
        private float lookDx = 0f;
        private float lookDy = 0f;
        private float pulseScale = 1f;
        private ValueAnimator busyAnim;

        MascotView(Context context, boolean showShadowAndBadge) {
            super(context);
            this.showShadowAndBadge = showShadowAndBadge;
            setLayerType(LAYER_TYPE_SOFTWARE, null);

            basePath.moveTo(8f, 21f);
            basePath.cubicTo(4f, 14f, 10f, 8f, 16f, 10f);
            basePath.cubicTo(19f, 3f, 29f, 4f, 32f, 10f);
            basePath.cubicTo(40f, 8f, 45f, 15f, 42f, 22f);
            basePath.cubicTo(49f, 29f, 42f, 37f, 35f, 37f);
            basePath.cubicTo(31f, 45f, 22f, 45f, 17f, 40f);
            basePath.cubicTo(9f, 43f, 3f, 36f, 6f, 30f);
            basePath.cubicTo(1f, 27f, 3f, 22f, 8f, 21f);
            basePath.close();

            shadowPaint.setColor(0x38000000);
            shadowPaint.setStyle(Paint.Style.FILL);

            bodyPaint.setStyle(Paint.Style.FILL);

            rimPaint.setColor(0x55FFFFFF);
            rimPaint.setStyle(Paint.Style.STROKE);

            eyePaint.setColor(0xFF181B25);
            eyePaint.setStyle(Paint.Style.FILL);

            badgePaint.setColor(COL_ACCENT);
            badgePaint.setStyle(Paint.Style.FILL);
            badgeRing.setColor(0xFF181B22);
            badgeRing.setStyle(Paint.Style.STROKE);
        }

        void setStatus(boolean busy, boolean unread) {
            boolean wasBusy = this.busy;
            this.busy = busy;
            this.unread = unread;
            if (busy && !wasBusy) {
                startBusyPulse();
            } else if (!busy && wasBusy) {
                stopBusyPulse();
            }
            invalidate();
        }

        void setListeningLevel(float rms) {
            float target = 1f + Math.min(1f, Math.max(0f, rms)) * 0.06f;
            pulseScale = pulseScale * 0.65f + target * 0.35f;
            invalidate();
        }

        void setEyeLook(float vx, float vy) {
            float maxShift = 1.6f;
            lookDx = Math.max(-maxShift, Math.min(maxShift, vx * 0.14f));
            lookDy = Math.max(-maxShift, Math.min(maxShift, vy * 0.14f));
            invalidate();
        }

        void triggerBlink() {
            ValueAnimator a = ValueAnimator.ofFloat(0f, 1f, 1f, 0f);
            a.setDuration(190L);
            a.addUpdateListener(anim -> {
                blinkClose = (Float) anim.getAnimatedValue();
                invalidate();
            });
            a.start();
        }

        private void startBusyPulse() {
            stopBusyPulse();
            busyAnim = ValueAnimator.ofFloat(0.97f, 1.04f);
            busyAnim.setDuration(800L);
            busyAnim.setRepeatMode(ValueAnimator.REVERSE);
            busyAnim.setRepeatCount(ValueAnimator.INFINITE);
            busyAnim.addUpdateListener(anim -> {
                pulseScale = (Float) anim.getAnimatedValue();
                invalidate();
            });
            busyAnim.start();
        }

        private void stopBusyPulse() {
            if (busyAnim != null) {
                busyAnim.cancel();
                busyAnim = null;
            }
            pulseScale = 1f;
        }

        @Override
        protected void onDetachedFromWindow() {
            stopBusyPulse();
            super.onDetachedFromWindow();
        }

        @Override
        protected void onDraw(Canvas canvas) {
            int w = getWidth();
            int h = getHeight();
            if (w <= 0 || h <= 0) {
                return;
            }
            float pad = showShadowAndBadge ? w * 0.13f : w * 0.04f;
            float avail = Math.min(w, h) - pad * 2f;
            float scale = avail / 48f;
            float ox = (w - avail) * 0.5f;
            float oy = (h - avail) * 0.5f;

            canvas.save();
            canvas.scale(pulseScale, pulseScale, w * 0.5f, h * 0.5f);

            matrix.reset();
            matrix.setScale(scale, scale);
            matrix.postTranslate(ox, oy);
            scaledPath.reset();
            basePath.transform(matrix, scaledPath);

            if (showShadowAndBadge) {
                shadowPaint.setShadowLayer(avail * 0.14f, 0f, avail * 0.07f, 0x44000000);
                canvas.drawPath(scaledPath, shadowPaint);
            }

            RadialGradient grad = new RadialGradient(
                    ox + 15f * scale,
                    oy + 11f * scale,
                    39f * scale,
                    new int[] {0xFFFFFFFF, 0xFFF0EFF8, 0xFFD9DCEC, 0xFFB9C1D8},
                    new float[] {0f, 0.42f, 0.80f, 1f},
                    Shader.TileMode.CLAMP);
            bodyPaint.setShader(grad);
            canvas.drawPath(scaledPath, bodyPaint);

            rimPaint.setStrokeWidth(Math.max(1f, scale * 0.55f));
            canvas.drawPath(scaledPath, rimPaint);

            // Expressive eyes
            float exOff = lookDx * scale + (busy ? 0.9f * scale : 0f);
            float eyOff = lookDy * scale + (busy ? -1.4f * scale : 0f);
            float rx = 1.9f * scale;
            float ry = Math.max(0.55f * scale, 3.2f * scale * (1f - blinkClose * 0.86f));
            float cy = oy + 21f * scale + eyOff;
            float lx = ox + 20f * scale + exOff;
            float rxPos = ox + 28f * scale + exOff;

            canvas.drawOval(lx - rx, cy - ry, lx + rx, cy + ry, eyePaint);
            canvas.drawOval(rxPos - rx, cy - ry, rxPos + rx, cy + ry, eyePaint);

            canvas.restore();

            if (showShadowAndBadge && (unread || busy)) {
                float br = avail * 0.115f;
                float bx = ox + 40f * scale;
                float by = oy + 9f * scale;
                badgePaint.setColor(unread ? COL_ACCENT : 0xFF9EA6BA);
                badgeRing.setStrokeWidth(Math.max(2f, avail * 0.045f));
                canvas.drawCircle(bx, by, br, badgePaint);
                canvas.drawCircle(bx, by, br, badgeRing);
            }
        }
    }

    /** Crisp animated chevron for the inline mode selector. */
    private static final class ChevronView extends View {
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private boolean expanded;

        ChevronView(Context context, int color) {
            super(context);
            paint.setColor(color);
            paint.setStyle(Paint.Style.STROKE);
            paint.setStrokeCap(Paint.Cap.ROUND);
            paint.setStrokeJoin(Paint.Join.ROUND);
        }

        void setExpanded(boolean expanded) {
            this.expanded = expanded;
            invalidate();
        }

        @Override
        protected void onDraw(Canvas canvas) {
            float w = getWidth();
            float h = getHeight();
            paint.setStrokeWidth(Math.max(2f, w * 0.12f));
            float mx = w * 0.5f;
            float my = h * 0.52f;
            float dx = w * 0.28f;
            float dy = h * 0.18f;
            Path p = new Path();
            if (expanded) {
                p.moveTo(mx - dx, my + dy);
                p.lineTo(mx, my - dy);
                p.lineTo(mx + dx, my + dy);
            } else {
                p.moveTo(mx - dx, my - dy);
                p.lineTo(mx, my + dy);
                p.lineTo(mx + dx, my - dy);
            }
            canvas.drawPath(p, paint);
        }
    }

    /** Crisp custom vector icons (close, mic, send-up, pause, play, check, screen). */
    static final class GlyphView extends View {
        static final int KIND_CLOSE = 1;
        static final int KIND_MIC = 2;
        static final int KIND_SEND_UP = 3;
        static final int KIND_PAUSE = 4;
        static final int KIND_PLAY = 5;
        static final int KIND_CHECK = 6;
        static final int KIND_SCREEN = 7;

        private final Paint stroke = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
        private int kind;
        private final int glyphPx;

        GlyphView(Context context, int kind, int color, int glyphPx) {
            super(context);
            this.kind = kind;
            this.glyphPx = glyphPx;
            stroke.setColor(color);
            stroke.setStyle(Paint.Style.STROKE);
            stroke.setStrokeCap(Paint.Cap.ROUND);
            stroke.setStrokeJoin(Paint.Join.ROUND);
            fill.setColor(color);
            fill.setStyle(Paint.Style.FILL);
        }

        void setKind(int kind) {
            this.kind = kind;
            invalidate();
        }

        void setColor(int color) {
            stroke.setColor(color);
            fill.setColor(color);
            invalidate();
        }

        @Override
        protected void onDraw(Canvas canvas) {
            float cx = getWidth() * 0.5f;
            float cy = getHeight() * 0.5f;
            float r = glyphPx * 0.45f;
            stroke.setStrokeWidth(Math.max(2.5f, glyphPx * 0.115f));

            switch (kind) {
                case KIND_CLOSE:
                    canvas.drawLine(cx - r * 0.72f, cy - r * 0.72f, cx + r * 0.72f, cy + r * 0.72f, stroke);
                    canvas.drawLine(cx + r * 0.72f, cy - r * 0.72f, cx - r * 0.72f, cy + r * 0.72f, stroke);
                    break;
                case KIND_MIC: {
                    float mw = r * 0.46f;
                    float mh = r * 0.85f;
                    RectF capsule = new RectF(cx - mw, cy - mh * 1.05f, cx + mw, cy + mh * 0.25f);
                    canvas.drawRoundRect(capsule, mw, mw, stroke);
                    RectF arc = new RectF(cx - r * 0.82f, cy - r * 0.45f, cx + r * 0.82f, cy + r * 0.65f);
                    canvas.drawArc(arc, 0f, 180f, false, stroke);
                    canvas.drawLine(cx, cy + r * 0.65f, cx, cy + r * 1.05f, stroke);
                    break;
                }
                case KIND_SEND_UP: {
                    canvas.drawLine(cx, cy + r * 0.78f, cx, cy - r * 0.78f, stroke);
                    Path head = new Path();
                    head.moveTo(cx - r * 0.62f, cy - r * 0.16f);
                    head.lineTo(cx, cy - r * 0.80f);
                    head.lineTo(cx + r * 0.62f, cy - r * 0.16f);
                    canvas.drawPath(head, stroke);
                    break;
                }
                case KIND_PAUSE: {
                    float barW = r * 0.34f;
                    float barH = r * 1.25f;
                    canvas.drawRoundRect(cx - r * 0.58f, cy - barH * 0.5f, cx - r * 0.58f + barW, cy + barH * 0.5f, barW * 0.5f, barW * 0.5f, fill);
                    canvas.drawRoundRect(cx + r * 0.58f - barW, cy - barH * 0.5f, cx + r * 0.58f, cy + barH * 0.5f, barW * 0.5f, barW * 0.5f, fill);
                    break;
                }
                case KIND_PLAY: {
                    Path tri = new Path();
                    tri.moveTo(cx - r * 0.45f, cy - r * 0.68f);
                    tri.lineTo(cx + r * 0.72f, cy);
                    tri.lineTo(cx - r * 0.45f, cy + r * 0.68f);
                    tri.close();
                    canvas.drawPath(tri, fill);
                    break;
                }
                case KIND_CHECK: {
                    Path chk = new Path();
                    chk.moveTo(cx - r * 0.72f, cy + r * 0.04f);
                    chk.lineTo(cx - r * 0.16f, cy + r * 0.60f);
                    chk.lineTo(cx + r * 0.78f, cy - r * 0.56f);
                    canvas.drawPath(chk, stroke);
                    break;
                }
                case KIND_SCREEN: {
                    // 4-corner viewfinder frame + center dot (screen capture)
                    float b = r * 0.86f;
                    float leg = r * 0.42f;
                    Path p = new Path();
                    // top-left
                    p.moveTo(cx - b, cy - b + leg);
                    p.lineTo(cx - b, cy - b);
                    p.lineTo(cx - b + leg, cy - b);
                    // top-right
                    p.moveTo(cx + b - leg, cy - b);
                    p.lineTo(cx + b, cy - b);
                    p.lineTo(cx + b, cy - b + leg);
                    // bottom-right
                    p.moveTo(cx + b, cy + b - leg);
                    p.lineTo(cx + b, cy + b);
                    p.lineTo(cx + b - leg, cy + b);
                    // bottom-left
                    p.moveTo(cx - b + leg, cy + b);
                    p.lineTo(cx - b, cy + b);
                    p.lineTo(cx - b, cy + b - leg);
                    canvas.drawPath(p, stroke);
                    canvas.drawCircle(cx, cy, r * 0.18f, fill);
                    break;
                }
                default:
                    break;
            }
        }
    }

    /** Live scrolling RMS waveform bars inside the voice capsule. */
    private static final class WaveformView extends View {
        private static final int BARS = 26;
        private final float[] samples = new float[BARS];
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);

        WaveformView(Context context, int color) {
            super(context);
            paint.setColor(color);
            paint.setStyle(Paint.Style.FILL);
            reset();
        }

        void reset() {
            for (int i = 0; i < BARS; i++) {
                samples[i] = 0.08f;
            }
            invalidate();
        }

        void pushLevel(float rms) {
            System.arraycopy(samples, 1, samples, 0, BARS - 1);
            samples[BARS - 1] = Math.max(0.08f, Math.min(1f, rms));
            invalidate();
        }

        @Override
        protected void onDraw(Canvas canvas) {
            int w = getWidth();
            int h = getHeight();
            if (w <= 0 || h <= 0) {
                return;
            }
            float step = (float) w / BARS;
            float barW = Math.max(3f, step * 0.52f);
            float cy = h * 0.5f;
            for (int i = 0; i < BARS; i++) {
                float bh = Math.max(barW, samples[i] * (h - 4f));
                float x = i * step + (step - barW) * 0.5f;
                canvas.drawRoundRect(x, cy - bh * 0.5f, x + barW, cy + bh * 0.5f, barW * 0.5f, barW * 0.5f, paint);
            }
        }
    }
}
