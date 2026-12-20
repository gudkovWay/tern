package so.stencil.platform;

import android.animation.ValueAnimator;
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
import android.graphics.ColorFilter;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.graphics.Typeface;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.provider.Settings;
import android.text.TextUtils;
import android.util.DisplayMetrics;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.view.animation.DecelerateInterpolator;
import android.view.inputmethod.InputMethodManager;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Floating system overlay assistant dot and compact glass card drawn over other apps
 * via {@code TYPE_APPLICATION_OVERLAY}.
 *
 * Security invariants:
 * - Immediately removes all overlay windows, cancels active microphone recording, and
 *   clears visible reply/attachment contents whenever the host app engages biometric lock
 *   or {@code ACTION_SCREEN_OFF} fires.
 * - Never focuses or launches the main activity when dispatching overlay actions or
 *   receiving shared items from other apps.
 */
public final class FloatingAssistantService extends Service {
    private static final String TAG = "stencil";
    private static final String PREFS = "stencil_overlay";
    private static final String PREF_ENABLED = "overlay_enabled";
    private static final String PREF_DOT_Y = "dot_y_ratio";
    private static final String PREF_DOT_RIGHT = "dot_right";
    private static final String CHANNEL_ID = "stencil_floating_overlay";
    private static final int NOTIFICATION_ID = 42401;

    static final String ACTION_START = "so.stencil.platform.overlay.START";
    static final String ACTION_STOP = "so.stencil.platform.overlay.STOP";
    static final String ACTION_LOCK_CHANGED = "so.stencil.platform.overlay.LOCK_CHANGED";
    static final String ACTION_OPEN_SHARE = "so.stencil.platform.overlay.OPEN_SHARE";
    static final String EXTRA_LOCKED = "locked";
    static final String EXTRA_SHARED_TEXT = "shared_text";
    static final String EXTRA_IMAGE_PATHS = "image_paths";

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final AtomicLong NEXT_REQ_ID = new AtomicLong(1);

    private static volatile FloatingAssistantService instance;
    private static volatile boolean appLocked = false;
    private static volatile String headerTitle = "Assistant";
    private static volatile String[] modeIds = new String[] {"assistant", "agent1", "agent2"};
    private static volatile String[] modeLabels = new String[] {"Assistant", "Agent 1", "Agent 2"};
    private static volatile String[] actionLabels = new String[] {"Спросить", "Вкладку", "Вкладку"};
    private static volatile String lastStatus = "";
    private static volatile String lastReply = "";
    private static volatile boolean lastBusy = false;
    private static volatile boolean lastUnread = false;

    private WindowManager wm;
    private BroadcastReceiver screenOffReceiver;

    private View dotRoot;
    private WindowManager.LayoutParams dotParams;
    private DotDrawable dotDrawable;

    private View dismissRoot;
    private WindowManager.LayoutParams dismissParams;

    private View cardRoot;
    private WindowManager.LayoutParams cardParams;
    private TextView cardTitleView;
    private TextView cardStatusView;
    private TextView cardReplyView;
    private ScrollView cardReplyScroll;
    private LinearLayout cardShareStrip;
    private TextView cardShareLabel;
    private EditText cardInput;
    private Button cardVoiceBtn;
    private Button cardSendBtn;
    private final List<Button> modeButtons = new ArrayList<>();

    private int selectedMode = 0;
    private boolean cardVisible = false;
    private boolean voiceRecording = false;
    private String pendingSharedText = "";
    private final ArrayList<String> pendingImagePaths = new ArrayList<>();

    private float downRawX;
    private float downRawY;
    private int startX;
    private int startY;
    private boolean dragging;

    /** Shared preference check for whether the user enabled the floating dot. */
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
            String id0, String label0, String act0,
            String id1, String label1, String act1,
            String id2, String label2, String act2) {
        if (title != null && !title.isEmpty()) {
            headerTitle = title;
        }
        modeIds = new String[] {id0, id1, id2};
        modeLabels = new String[] {label0, label1, label2};
        actionLabels = new String[] {act0, act1, act2};
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(svc::refreshLabels);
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
            if (Build.VERSION.SDK_INT >= 26) {
                context.startForegroundService(intent);
            } else {
                context.startService(intent);
            }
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
        intent.putStringArrayListExtra(EXTRA_IMAGE_PATHS, imagePaths != null ? imagePaths : new ArrayList<>());
        try {
            if (Build.VERSION.SDK_INT >= 26) {
                context.startForegroundService(intent);
            } else {
                context.startService(intent);
            }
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
        startAsForeground();
        registerScreenOff();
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
        if (ACTION_OPEN_SHARE.equals(action) && intent != null) {
            String text = intent.getStringExtra(EXTRA_SHARED_TEXT);
            ArrayList<String> imgs = intent.getStringArrayListExtra(EXTRA_IMAGE_PATHS);
            pendingSharedText = text != null ? text : "";
            pendingImagePaths.clear();
            if (imgs != null) {
                pendingImagePaths.addAll(imgs);
            }
            showCard();
            refreshShareStrip();
        }
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        super.onDestroy();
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
        teardownAllViews();
    }

    private void startAsForeground() {
        NotificationManager nm = (NotificationManager) getSystemService(NOTIFICATION_SERVICE);
        if (nm != null && Build.VERSION.SDK_INT >= 26) {
            NotificationChannel ch = new NotificationChannel(
                    CHANNEL_ID,
                    "Плавающий ассистент",
                    NotificationManager.IMPORTANCE_MIN);
            ch.setShowBadge(false);
            nm.createNotificationChannel(ch);
        }
        Intent launch = new Intent(this, StencilActivity.class);
        launch.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        int piFlags = Build.VERSION.SDK_INT >= 23
                ? PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE
                : PendingIntent.FLAG_UPDATE_CURRENT;
        PendingIntent pi = PendingIntent.getActivity(this, 0, launch, piFlags);
        Notification.Builder nb = Build.VERSION.SDK_INT >= 26
                ? new Notification.Builder(this, CHANNEL_ID)
                : new Notification.Builder(this);
        Notification notif = nb
                .setContentTitle(headerTitle)
                .setContentText("Плавающий кружок активен поверх приложений")
                .setSmallIcon(android.R.drawable.ic_btn_speak_now)
                .setOngoing(true)
                .setContentIntent(pi)
                .build();
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                startForeground(
                        NOTIFICATION_ID,
                        notif,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
            } else {
                startForeground(NOTIFICATION_ID, notif);
            }
        } catch (Exception e) {
            Log.w(TAG, "startForeground failed", e);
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

    private void handleLocked() {
        if (voiceRecording) {
            voiceRecording = false;
            VoiceRecorder.cancel();
        }
        pendingSharedText = "";
        pendingImagePaths.clear();
        teardownAllViews();
    }

    private void teardownAllViews() {
        hideCard();
        hideDismissTarget();
        if (dotRoot != null && wm != null) {
            try {
                wm.removeView(dotRoot);
            } catch (Exception ignored) {
            }
            dotRoot = null;
        }
    }

    private int dp(int value) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, value, getResources().getDisplayMetrics()));
    }

    private int overlayType() {
        return Build.VERSION.SDK_INT >= 26
                ? WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
                : WindowManager.LayoutParams.TYPE_PHONE;
    }

    private void ensureDotMounted() {
        if (dotRoot != null || wm == null || appLocked || !canDrawOverlays(this)) {
            return;
        }
        int size = dp(48);
        FrameLayout container = new FrameLayout(this);
        container.setAlpha(0.84f);

        View orb = new View(this);
        dotDrawable = new DotDrawable(dp(38));
        dotDrawable.setState(lastBusy, lastUnread);
        orb.setBackground(dotDrawable);
        FrameLayout.LayoutParams orbLp = new FrameLayout.LayoutParams(dp(38), dp(38), Gravity.CENTER);
        container.addView(orb, orbLp);

        DisplayMetrics dm = getResources().getDisplayMetrics();
        SharedPreferences sp = getSharedPreferences(PREFS, MODE_PRIVATE);
        boolean onRight = sp.getBoolean(PREF_DOT_RIGHT, true);
        float yRatio = sp.getFloat(PREF_DOT_Y, 0.38f);
        int margin = dp(8);
        int initX = onRight ? (dm.widthPixels - size - margin) : margin;
        int initY = Math.max(dp(72), Math.min(dm.heightPixels - dp(160), Math.round(dm.heightPixels * yRatio)));

        dotParams = new WindowManager.LayoutParams(
                size,
                size,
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
        } catch (Exception e) {
            Log.w(TAG, "failed to attach floating dot", e);
        }
    }

    private boolean handleDotTouch(MotionEvent ev) {
        if (dotRoot == null || dotParams == null) {
            return false;
        }
        int slop = dp(8);
        switch (ev.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                downRawX = ev.getRawX();
                downRawY = ev.getRawY();
                startX = dotParams.x;
                startY = dotParams.y;
                dragging = false;
                dotRoot.setAlpha(1.0f);
                return true;
            case MotionEvent.ACTION_MOVE: {
                float dx = ev.getRawX() - downRawX;
                float dy = ev.getRawY() - downRawY;
                if (!dragging && (Math.abs(dx) > slop || Math.abs(dy) > slop)) {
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
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL:
                if (dragging) {
                    hideDismissTarget();
                    DisplayMetrics dm = getResources().getDisplayMetrics();
                    boolean inDismiss = ev.getRawY() > dm.heightPixels - dp(110)
                            && Math.abs(ev.getRawX() - dm.widthPixels * 0.5f) < dp(72);
                    if (inDismiss) {
                        setEnabled(this, false);
                        Toast.makeText(this, "Кружок скрыт (включи снова в Настройках)", Toast.LENGTH_SHORT).show();
                        return true;
                    }
                    snapDotToEdge();
                } else {
                    toggleCard();
                }
                if (dotRoot != null) {
                    dotRoot.setAlpha(cardVisible ? 1.0f : 0.84f);
                }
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
        int margin = dp(8);
        int dotW = dotParams.width;
        boolean snapRight = (dotParams.x + dotW / 2) >= (dm.widthPixels / 2);
        int targetX = snapRight ? (dm.widthPixels - dotW - margin) : margin;
        int clampedY = Math.max(dp(48), Math.min(dm.heightPixels - dp(120), dotParams.y));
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
        TextView tv = new TextView(this);
        tv.setText("×");
        tv.setTextColor(Color.WHITE);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 24);
        tv.setGravity(Gravity.CENTER);
        GradientDrawable bg = new GradientDrawable();
        bg.setShape(GradientDrawable.OVAL);
        bg.setColor(0xCC24262C);
        bg.setStroke(dp(1), 0x66FFFFFF);
        tv.setBackground(bg);

        dismissParams = new WindowManager.LayoutParams(
                sz,
                sz,
                overlayType(),
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE,
                PixelFormat.TRANSLUCENT);
        dismissParams.gravity = Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL;
        dismissParams.y = dp(36);
        try {
            wm.addView(tv, dismissParams);
            dismissRoot = tv;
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

    private void toggleCard() {
        if (cardVisible) {
            hideCard();
        } else {
            showCard();
        }
    }

    private void showCard() {
        if (appLocked || wm == null || !canDrawOverlays(this)) {
            return;
        }
        lastUnread = false;
        if (dotDrawable != null) {
            dotDrawable.setState(lastBusy, false);
        }
        if (cardVisible && cardRoot != null) {
            refreshStatusUi();
            refreshShareStrip();
            return;
        }
        buildCardView();
        DisplayMetrics dm = getResources().getDisplayMetrics();
        int width = Math.min(dm.widthPixels - dp(24), dp(384));
        cardParams = new WindowManager.LayoutParams(
                width,
                WindowManager.LayoutParams.WRAP_CONTENT,
                overlayType(),
                WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                        | WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH,
                PixelFormat.TRANSLUCENT);
        cardParams.gravity = Gravity.TOP | Gravity.CENTER_HORIZONTAL;
        cardParams.y = dp(64);
        cardParams.softInputMode = WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE;
        try {
            wm.addView(cardRoot, cardParams);
            cardVisible = true;
            refreshLabels();
            refreshStatusUi();
            refreshShareStrip();
        } catch (Exception e) {
            Log.w(TAG, "failed to open floating assistant card", e);
            cardRoot = null;
            cardVisible = false;
        }
    }

    private void hideCard() {
        if (voiceRecording) {
            voiceRecording = false;
            VoiceRecorder.cancel();
        }
        if (cardInput != null) {
            InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
            if (imm != null) {
                imm.hideSoftInputFromWindow(cardInput.getWindowToken(), 0);
            }
        }
        if (cardRoot != null && wm != null) {
            try {
                wm.removeView(cardRoot);
            } catch (Exception ignored) {
            }
        }
        cardRoot = null;
        cardVisible = false;
        modeButtons.clear();
    }

    private void buildCardView() {
        LinearLayout root = new LinearLayout(this) {
            @Override
            public boolean dispatchKeyEvent(KeyEvent event) {
                if (event.getKeyCode() == KeyEvent.KEYCODE_BACK
                        && event.getAction() == KeyEvent.ACTION_UP) {
                    hideCard();
                    return true;
                }
                return super.dispatchKeyEvent(event);
            }
        };
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(dp(14), dp(12), dp(14), dp(12));
        GradientDrawable cardBg = new GradientDrawable();
        cardBg.setCornerRadius(dp(22));
        cardBg.setColor(0xF01C1E24);
        cardBg.setStroke(dp(1), 0x33FFFFFF);
        root.setBackground(cardBg);
        root.setElevation(dp(16));
        root.setOnTouchListener((v, ev) -> {
            if (ev.getActionMasked() == MotionEvent.ACTION_OUTSIDE) {
                hideCard();
                return true;
            }
            return false;
        });

        // Header row: title + close button
        LinearLayout head = new LinearLayout(this);
        head.setOrientation(LinearLayout.HORIZONTAL);
        head.setGravity(Gravity.CENTER_VERTICAL);

        cardTitleView = new TextView(this);
        cardTitleView.setText(headerTitle);
        cardTitleView.setTextColor(0xFFF4F6FA);
        cardTitleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15);
        cardTitleView.setTypeface(Typeface.DEFAULT_BOLD);
        LinearLayout.LayoutParams titleLp = new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f);
        head.addView(cardTitleView, titleLp);

        Button closeBtn = makePillButton("×", false);
        closeBtn.setMinWidth(dp(32));
        closeBtn.setMinimumWidth(dp(32));
        closeBtn.setPadding(dp(10), dp(4), dp(10), dp(4));
        closeBtn.setOnClickListener(v -> hideCard());
        head.addView(closeBtn);
        root.addView(head);

        // Mode switcher row
        LinearLayout modes = new LinearLayout(this);
        modes.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams modesLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        modesLp.topMargin = dp(8);
        modeButtons.clear();
        for (int i = 0; i < 3; i++) {
            final int idx = i;
            Button b = makePillButton(modeLabels[i], i == selectedMode);
            LinearLayout.LayoutParams blp = new LinearLayout.LayoutParams(0, dp(32), 1f);
            if (i > 0) {
                blp.leftMargin = dp(6);
            }
            b.setOnClickListener(v -> {
                selectedMode = idx;
                refreshLabels();
            });
            modes.addView(b, blp);
            modeButtons.add(b);
        }
        root.addView(modes, modesLp);

        // Optional shared attachment strip
        cardShareStrip = new LinearLayout(this);
        cardShareStrip.setOrientation(LinearLayout.HORIZONTAL);
        cardShareStrip.setGravity(Gravity.CENTER_VERTICAL);
        cardShareStrip.setPadding(dp(10), dp(6), dp(8), dp(6));
        GradientDrawable shareBg = new GradientDrawable();
        shareBg.setCornerRadius(dp(12));
        shareBg.setColor(0x22FFFFFF);
        cardShareStrip.setBackground(shareBg);
        LinearLayout.LayoutParams shareLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        shareLp.topMargin = dp(8);
        cardShareLabel = new TextView(this);
        cardShareLabel.setTextColor(0xFFD5DAE5);
        cardShareLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        cardShareLabel.setMaxLines(2);
        cardShareLabel.setEllipsize(TextUtils.TruncateAt.END);
        cardShareStrip.addView(cardShareLabel, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        Button clearShare = makePillButton("×", false);
        clearShare.setPadding(dp(8), dp(2), dp(8), dp(2));
        clearShare.setOnClickListener(v -> {
            pendingSharedText = "";
            pendingImagePaths.clear();
            refreshShareStrip();
        });
        cardShareStrip.addView(clearShare);
        cardShareStrip.setVisibility(View.GONE);
        root.addView(cardShareStrip, shareLp);

        // Status & reply box
        cardStatusView = new TextView(this);
        cardStatusView.setTextColor(0xFF9AA3B5);
        cardStatusView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        LinearLayout.LayoutParams stLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        stLp.topMargin = dp(6);
        cardStatusView.setVisibility(View.GONE);
        root.addView(cardStatusView, stLp);

        cardReplyScroll = new ScrollView(this);
        cardReplyView = new TextView(this);
        cardReplyView.setTextColor(0xFFEAECEF);
        cardReplyView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13.5f);
        cardReplyView.setTextIsSelectable(true);
        cardReplyScroll.addView(cardReplyView);
        LinearLayout.LayoutParams repLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(120));
        repLp.topMargin = dp(6);
        cardReplyScroll.setVisibility(View.GONE);
        root.addView(cardReplyScroll, repLp);

        // Input box
        cardInput = new EditText(this);
        cardInput.setHint("Напиши или продиктуй задачу…");
        cardInput.setHintTextColor(0xFF7D8596);
        cardInput.setTextColor(0xFFF5F7FA);
        cardInput.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14.5f);
        cardInput.setMinLines(2);
        cardInput.setMaxLines(4);
        cardInput.setGravity(Gravity.TOP | Gravity.START);
        cardInput.setPadding(dp(12), dp(10), dp(12), dp(10));
        GradientDrawable inputBg = new GradientDrawable();
        inputBg.setCornerRadius(dp(14));
        inputBg.setColor(0xFF262A33);
        inputBg.setStroke(dp(1), 0x26FFFFFF);
        cardInput.setBackground(inputBg);
        LinearLayout.LayoutParams inLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        inLp.topMargin = dp(10);
        root.addView(cardInput, inLp);

        // Action bar: Voice + Submit
        LinearLayout acts = new LinearLayout(this);
        acts.setOrientation(LinearLayout.HORIZONTAL);
        acts.setGravity(Gravity.CENTER_VERTICAL);
        LinearLayout.LayoutParams actsLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        actsLp.topMargin = dp(10);

        cardVoiceBtn = makePillButton("Голос", false);
        cardVoiceBtn.setOnClickListener(v -> toggleVoiceCapture());
        LinearLayout.LayoutParams voiceLp = new LinearLayout.LayoutParams(0, dp(38), 1f);
        voiceLp.rightMargin = dp(8);
        acts.addView(cardVoiceBtn, voiceLp);

        cardSendBtn = makePillButton(actionLabels[selectedMode], true);
        cardSendBtn.setOnClickListener(v -> submitOverlayPrompt());
        LinearLayout.LayoutParams sendLp = new LinearLayout.LayoutParams(0, dp(38), 1.35f);
        acts.addView(cardSendBtn, sendLp);

        root.addView(acts, actsLp);
        cardRoot = root;
    }

    private Button makePillButton(String label, boolean primary) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(label);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13.5f);
        b.setTextColor(primary ? Color.WHITE : 0xFFE3E7F0);
        b.setPadding(dp(12), dp(4), dp(12), dp(4));
        b.setStateListAnimator(null);
        GradientDrawable bg = new GradientDrawable();
        bg.setCornerRadius(dp(18));
        bg.setColor(primary ? 0xFFE07A5F : 0x26FFFFFF);
        b.setBackground(bg);
        return b;
    }

    private void stylePillButton(Button b, boolean active) {
        b.setTextColor(active ? Color.WHITE : 0xFFD0D5E0);
        GradientDrawable bg = new GradientDrawable();
        bg.setCornerRadius(dp(16));
        bg.setColor(active ? 0xFFE07A5F : 0x22FFFFFF);
        b.setBackground(bg);
    }

    private void refreshLabels() {
        if (cardTitleView != null) {
            cardTitleView.setText(headerTitle);
        }
        for (int i = 0; i < modeButtons.size() && i < modeLabels.length; i++) {
            Button b = modeButtons.get(i);
            b.setText(modeLabels[i]);
            stylePillButton(b, i == selectedMode);
        }
        if (cardSendBtn != null && selectedMode < actionLabels.length) {
            cardSendBtn.setText(actionLabels[selectedMode]);
        }
    }

    private void refreshStatusUi() {
        if (dotDrawable != null) {
            dotDrawable.setState(lastBusy, !cardVisible && lastUnread);
        }
        if (cardStatusView != null) {
            boolean showSt = !TextUtils.isEmpty(lastStatus);
            cardStatusView.setText(lastStatus);
            cardStatusView.setVisibility(showSt ? View.VISIBLE : View.GONE);
        }
        if (cardReplyScroll != null && cardReplyView != null) {
            boolean showRep = !TextUtils.isEmpty(lastReply);
            cardReplyView.setText(lastReply);
            cardReplyScroll.setVisibility(showRep ? View.VISIBLE : View.GONE);
        }
    }

    private void refreshShareStrip() {
        if (cardShareStrip == null || cardShareLabel == null) {
            return;
        }
        boolean hasText = !TextUtils.isEmpty(pendingSharedText);
        boolean hasImgs = !pendingImagePaths.isEmpty();
        if (!hasText && !hasImgs) {
            cardShareStrip.setVisibility(View.GONE);
            return;
        }
        StringBuilder sb = new StringBuilder();
        if (hasImgs) {
            sb.append("📎 ").append(pendingImagePaths.size()).append(" фото");
            if (hasText) {
                sb.append(" · ");
            }
        }
        if (hasText) {
            sb.append(pendingSharedText.replace('\n', ' ').trim());
        }
        cardShareLabel.setText(sb.toString());
        cardShareStrip.setVisibility(View.VISIBLE);
    }

    private void toggleVoiceCapture() {
        if (appLocked) {
            return;
        }
        if (!voiceRecording) {
            String res = VoiceRecorder.startWithContext(this);
            if ("ok".equals(res)) {
                voiceRecording = true;
                if (cardVoiceBtn != null) {
                    cardVoiceBtn.setText("Стоп ●");
                    stylePillButton(cardVoiceBtn, true);
                }
                if (cardStatusView != null) {
                    cardStatusView.setText("Запись голоса…");
                    cardStatusView.setVisibility(View.VISIBLE);
                }
            } else {
                String msg = res.startsWith("error:") ? res.substring(6).trim() : res;
                if (cardStatusView != null) {
                    cardStatusView.setText(msg.isEmpty() ? "Микрофон недоступен в фоне" : msg);
                    cardStatusView.setVisibility(View.VISIBLE);
                }
            }
        } else {
            voiceRecording = false;
            if (cardVoiceBtn != null) {
                cardVoiceBtn.setText("Голос");
                stylePillButton(cardVoiceBtn, false);
            }
            byte[] pcm = VoiceRecorder.stop();
            if (pcm == null || pcm.length < 1600) {
                if (cardStatusView != null) {
                    cardStatusView.setText("Слишком короткая запись");
                    cardStatusView.setVisibility(View.VISIBLE);
                }
                return;
            }
            if (cardStatusView != null) {
                cardStatusView.setText("Распознаю речь…");
                cardStatusView.setVisibility(View.VISIBLE);
            }
            try {
                StencilActivity.deliverOverlayVoicePcm(pcm);
            } catch (Throwable t) {
                Log.w(TAG, "overlay voice JNI unavailable", t);
            }
        }
    }

    private void applyVoiceDraft(String text, String error) {
        if (cardStatusView != null) {
            if (!TextUtils.isEmpty(error)) {
                cardStatusView.setText(error);
                cardStatusView.setVisibility(View.VISIBLE);
            } else {
                cardStatusView.setVisibility(View.GONE);
            }
        }
        if (cardInput != null && !TextUtils.isEmpty(text)) {
            String cur = cardInput.getText().toString();
            if (!cur.trim().isEmpty() && !cur.endsWith(" ") && !cur.endsWith("\n")) {
                cur = cur + " ";
            }
            cardInput.setText(cur + text);
            cardInput.setSelection(cardInput.getText().length());
        }
    }

    private void submitOverlayPrompt() {
        if (appLocked || cardInput == null) {
            return;
        }
        String prompt = cardInput.getText().toString().trim();
        if (prompt.isEmpty() && pendingSharedText.isEmpty() && pendingImagePaths.isEmpty()) {
            return;
        }
        long reqId = NEXT_REQ_ID.getAndIncrement();
        String mode = selectedMode < modeIds.length ? modeIds[selectedMode] : "assistant";
        String sharedText = pendingSharedText;
        String[] imgs = pendingImagePaths.toArray(new String[0]);

        cardInput.setText("");
        pendingSharedText = "";
        pendingImagePaths.clear();
        refreshShareStrip();

        lastBusy = true;
        lastStatus = selectedMode == 0 ? "Отправляю запрос…" : "Создаю вкладку на хосте…";
        refreshStatusUi();

        try {
            StencilActivity.deliverOverlayAction(reqId, mode, prompt, sharedText, imgs);
        } catch (Throwable t) {
            Log.w(TAG, "overlay action JNI unavailable", t);
            lastBusy = false;
            lastStatus = "Основной процесс не запущен — открой приложение один раз";
            refreshStatusUi();
        }
    }

    /** Crisp translucent glass orb with a 4-point star glyph and status badge. */
    private static final class DotDrawable extends Drawable {
        private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint ring = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint star = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint badge = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final int sizePx;
        private boolean busy;
        private boolean unread;

        DotDrawable(int sizePx) {
            this.sizePx = sizePx;
            fill.setColor(0xE81C1E26);
            fill.setStyle(Paint.Style.FILL);
            ring.setColor(0x66E07A5F);
            ring.setStyle(Paint.Style.STROKE);
            ring.setStrokeWidth(Math.max(2f, sizePx * 0.055f));
            star.setColor(0xFFF6F7FB);
            star.setStyle(Paint.Style.FILL);
            badge.setStyle(Paint.Style.FILL);
        }

        void setState(boolean busy, boolean unread) {
            this.busy = busy;
            this.unread = unread;
            ring.setColor(busy ? 0xFFE07A5F : (unread ? 0xFF6BCB77 : 0x66E07A5F));
            invalidateSelf();
        }

        @Override
        public void draw(Canvas canvas) {
            Rect b = getBounds();
            float cx = b.exactCenterX();
            float cy = b.exactCenterY();
            float r = Math.min(b.width(), b.height()) * 0.46f;
            canvas.drawCircle(cx, cy, r, fill);
            canvas.drawCircle(cx, cy, r, ring);

            // 4-point sparkle mascot glyph
            float outer = r * 0.56f;
            float inner = r * 0.19f;
            Path p = new Path();
            p.moveTo(cx, cy - outer);
            p.quadTo(cx + inner * 0.45f, cy - inner * 0.45f, cx + outer, cy);
            p.quadTo(cx + inner * 0.45f, cy + inner * 0.45f, cx, cy + outer);
            p.quadTo(cx - inner * 0.45f, cy + inner * 0.45f, cx - outer, cy);
            p.quadTo(cx - inner * 0.45f, cy - inner * 0.45f, cx, cy - outer);
            p.close();
            canvas.drawPath(p, star);

            if (busy || unread) {
                badge.setColor(busy ? 0xFFE07A5F : 0xFF6BCB77);
                float br = r * 0.22f;
                canvas.drawCircle(cx + r * 0.66f, cy - r * 0.66f, br, badge);
            }
        }

        @Override
        public int getIntrinsicWidth() {
            return sizePx;
        }

        @Override
        public int getIntrinsicHeight() {
            return sizePx;
        }

        @Override
        public void setAlpha(int alpha) {
            fill.setAlpha(alpha);
            ring.setAlpha(alpha);
            star.setAlpha(alpha);
        }

        @Override
        public void setColorFilter(ColorFilter cf) {
            fill.setColorFilter(cf);
            star.setColorFilter(cf);
        }

        @Override
        public int getOpacity() {
            return PixelFormat.TRANSLUCENT;
        }
    }
}
