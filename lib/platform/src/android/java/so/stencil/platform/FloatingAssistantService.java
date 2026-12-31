package so.stencil.platform;

import android.animation.Animator;
import android.animation.AnimatorListenerAdapter;
import android.animation.ValueAnimator;
import android.app.Dialog;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.SharedPreferences;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ColorFilter;
import android.graphics.LinearGradient;
import android.graphics.Matrix;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PathMeasure;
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
import android.text.SpannableStringBuilder;
import android.text.Spanned;
import android.text.TextUtils;
import android.text.TextWatcher;
import android.text.style.BackgroundColorSpan;
import android.text.style.ForegroundColorSpan;
import android.text.style.RelativeSizeSpan;
import android.text.style.StrikethroughSpan;
import android.text.style.StyleSpan;
import android.text.style.TypefaceSpan;
import android.text.style.UnderlineSpan;
import android.util.DisplayMetrics;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewTreeObserver;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsAnimation;
import android.view.WindowManager;
import android.view.animation.DecelerateInterpolator;
import android.view.animation.LinearInterpolator;
import android.view.animation.OvershootInterpolator;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.HorizontalScrollView;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;
import java.io.File;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Random;
import java.util.concurrent.atomic.AtomicLong;
import org.json.JSONArray;
import org.json.JSONObject;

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
    private static final int COL_PILL_BG = 0xEB181B22;
    private static final int COL_DOCK_RECESS = 0xD60E1117;
    private static final int COL_DOCK_SPECULAR = 0x32FFFFFF;
    private static final int COL_DOCK_ACTIVE_BG = 0xFFE07A5F;
    private static final int COL_COMPOSER_BG = 0xFF2A2E38;
    private static final int COL_SUB_SURFACE = 0x12FFFFFF;
    private static final int COL_ROW_ACTIVE = 0x1AFFFFFF;
    private static final int COL_TEXT_PRIMARY = 0xFFF5F6FA;
    private static final int COL_TEXT_SECONDARY = 0xFFB9BFCC;
    private static final int COL_PLACEHOLDER = 0xFF989FAF;
    private static final int COL_HAIRLINE_CARD = 0x24FFFFFF;
    private static final int COL_HAIRLINE_COMP = 0x1FFFFFFF;
    private static final int COL_ACCENT = 0xFFFF967A;
    private static final int COL_DONE_BLUE = 0xFF4DA3FF;
    private static final int COL_DONE_BLUE_BORDER = 0xCC4DA3FF;
    private static final int COL_BUSY_BLUE_BORDER = 0x9960A5FA;
    private static final int COL_MD_LINK = 0xFF6CB4FF;
    private static final int COL_MD_CODE_BG = 0x26FFFFFF;
    private static final int COL_AURORA_EMBER = 0xFFFF8F71;
    private static final int COL_AURORA_VIOLET = 0xFFA87FFB;
    private static final int COL_AURORA_CYAN = 0xFF4BC8D7;
    private static final int COL_ERROR = 0xFFFF918E;
    private static final int COL_SEND_INK = 0xFF191C22;
    private static final int COL_REC_DOT = 0xFFFF6B6B;

    private static final int DOCK_GROUP_NONE = 0;
    private static final int DOCK_GROUP_SCREEN = 1;
    private static final int DOCK_GROUP_REWRITE = 2;
    private static final int DOCK_GROUP_AGENT = 3;

    static final String ACTION_START = "so.stencil.platform.overlay.START";
    static final String ACTION_STOP = "so.stencil.platform.overlay.STOP";
    static final String ACTION_OPEN_SHARE = "so.stencil.platform.overlay.OPEN_SHARE";
    static final String EXTRA_SHARED_TEXT = "shared_text";
    static final String EXTRA_IMAGE_PATHS = "image_paths";
    static final String EXTRA_SOURCE_PACKAGE = "source_package";
    static final String EXTRA_SOURCE_TITLE = "source_title";
    private static volatile String lastCapturedContextJson = "";

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final AtomicLong NEXT_REQ_ID = new AtomicLong(1);
    private static final AtomicLong NEXT_VOICE_CAPTURE_ID = new AtomicLong(1);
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
    private static volatile OverlayActionsHelper.SpotlightSpec lastSpotlight = null;
    private static volatile boolean lastBusy = false;
    private static volatile boolean lastUnread = false;
    private static volatile String lastOutboxStatus = "";
    private static volatile boolean lastOutboxDelivered = false;
    private static volatile List<DesktopPaneTarget> livePaneTargets = new ArrayList<>();
    private static volatile List<QuickDirTarget> liveDirTargets = new ArrayList<>();
    private static volatile boolean hostTransportConnected = true;

    private static final class DesktopPaneTarget {
        final long id;
        final String label;
        final String cwd;
        final boolean busy;
        final boolean attaches;
        final String agent;
        final int splitCount;

        DesktopPaneTarget(long id, String label, String cwd, boolean busy, boolean attaches,
                String agent, int splitCount) {
            this.id = id;
            this.label = label;
            this.cwd = cwd;
            this.busy = busy;
            this.attaches = attaches;
            this.agent = agent;
            this.splitCount = splitCount;
        }
    }

    private static final class QuickDirTarget {
        final String path;
        final String label;

        QuickDirTarget(String path, String label) {
            this.path = path;
            this.label = label;
        }
    }

    private WindowManager wm;
    private BroadcastReceiver screenOffReceiver;
    private BroadcastReceiver userPresentReceiver;
    private BroadcastReceiver captureStateReceiver;
    private OverlaySpotlightView spotlightController;
    private OverlayRecallCard recallCard;

    // Floating edge handle / active corner mascot window
    private FrameLayout dotRoot;
    private WindowManager.LayoutParams dotParams;
    private EdgeHandleView edgeHandle;
    private FrameLayout cornerMascotShell;
    private GradientDrawable cornerMascotBg;
    private MascotView cornerMascot;
    private boolean dotMascotMode = false;
    private boolean dotOnRight = true;

    // Bottom dismiss zone while dragging
    private View dismissRoot;
    private WindowManager.LayoutParams dismissParams;

    // InlineFoldDock floating dark-glass capsule (expands inline from edge handle)
    private FrameLayout dockRoot;
    private WindowManager.LayoutParams dockParams;
    private DockCapsuleView dockCapsule;
    private LinearLayout dockRow;
    private MascotView dockMascot;
    private boolean dockVisible = false;
    private int dockExpandedGroup = DOCK_GROUP_NONE;
    private ValueAnimator dockAnim;
    private float dockDownRawX;
    private float dockDownRawY;
    private int dockStartY;
    private boolean dockDragging;

    // Expanded bottom glass card (Dialog owns a real Window for API 31+ blur)
    private Dialog cardDialog;
    private LinearLayout cardRoot;
    private int cardImeLiftY = 0;
    private WindowInsets cardLatestInsets;
    private ViewTreeObserver.OnGlobalLayoutListener cardImeLayoutListener;
    private final Runnable cardImeSyncRunnable = this::syncCardImeOffset;
    private MascotView headerMascot;
    private TextView modeNameView;
    private ChevronView modeChevronView;
    private TextView hostLabelView;
    private LinearLayout modeMenuBox;
    private ScrollView replyScroll;
    private TextView replyView;
    private TextView statusLineView;
    private LinearLayout sharePreviewBox;
    private HorizontalScrollView shareThumbsScroll;
    private LinearLayout shareThumbsRow;
    private ImageView shareThumbView;
    private TextView shareTitleView;
    private TextView shareSubView;
    private HorizontalScrollView targetChipsScroll;
    private LinearLayout targetChipsRow;
    private TextView outboxStatusView;
    private LinearLayout actionChipsRow;

    // Single unified bottom composer capsule (text mode <-> voice recording <-> transcribing)
    private FrameLayout composerFrame;
    private LinearLayout textComposerRow;
    private FrameLayout screenBtn;
    private GlyphView screenGlyph;
    private EditText promptInput;
    private FrameLayout enhanceBtn;
    private GlyphView enhanceGlyph;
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
    private String selectedTargetMode = "new_tab";
    private long selectedTargetPaneId = 0L;
    private String selectedTargetCwd = "";
    private String selectedTargetLabel = "";
    private boolean userPickedTarget = false;
    private boolean modeMenuOpen = false;
    private boolean cardVisible = false;
    private boolean voiceRecording = false;
    private boolean voicePaused = false;
    private boolean voiceTranscribing = false;
    private long activeVoiceCaptureId = 0L;
    private boolean voiceUsingFgs = false;
    private boolean enhancing = false;
    private long activeEnhanceReqId = 0L;
    private boolean enhanceUndoAvailable = false;
    private String preEnhanceDraft = "";
    private boolean suppressingDraftWatcher = false;
    private OverlayActionsHelper.SpotlightSpec pendingSpotlight = null;
    private long voiceElapsedMs = 0L;
    private long voiceStartedAtMs = 0L;
    private int savedSelectionStart = -1;
    private int savedSelectionEnd = -1;
    private String savedDraftText = "";
    private String pendingSharedText = "";
    private String pendingSourcePackage = "";
    private String pendingWindowTitle = "";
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
            boolean cornerVisible = dotMascotMode && !cardVisible && !dockVisible
                    && !hostForeground && !dictationOverlayActive;
            if (appLocked || (!cardVisible && !dockVisible && !cornerVisible)) {
                return;
            }
            if (cardVisible && headerMascot != null && !lastBusy && !headerMascot.isSleeping()) {
                headerMascot.triggerBlink();
            }
            if (dockVisible && dockMascot != null && !lastBusy && !dockMascot.isSleeping()) {
                dockMascot.triggerBlink();
            }
            if (cornerVisible && cornerMascot != null && !lastBusy && !cornerMascot.isSleeping()) {
                cornerMascot.triggerBlink();
            }
            MAIN.postDelayed(this, 4200L + RNG.nextInt(3800));
        }
    };

    private final Runnable dockIdleSleepRunnable = new Runnable() {
        @Override
        public void run() {
            if (dockVisible && dockMascot != null && !appLocked && !lastBusy && !voiceRecording) {
                dockMascot.setSleeping(true);
            }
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

    static void setEnabledPref(Context context, boolean enabled) {
        SharedPreferences sp = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        sp.edit().putBoolean(PREF_ENABLED, enabled).apply();
    }

    static boolean isOverlayMounted() {
        FloatingAssistantService svc = instance;
        return svc != null && svc.dotRoot != null;
    }

    static boolean canDrawOverlays(Context context) {
        return Build.VERSION.SDK_INT < 23 || Settings.canDrawOverlays(context);
    }

    static void setEnabled(Context context, boolean enabled) {
        setEnabledPref(context, enabled);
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
            lastSpotlight = null;
            lastBusy = false;
            lastUnread = false;
            lastCapturedContextJson = "";
            livePaneTargets = new ArrayList<>();
            liveDirTargets = new ArrayList<>();
            FloatingAssistantService svc = instance;
            if (svc != null) {
                MAIN.post(svc::handleLocked);
            }
            return;
        }
        OutboxStore.requestFlush(context, "overlay_unlocked");
        if (isEnabled(context) && canDrawOverlays(context)) {
            startOverlay(context);
        }
    }

    static void updateTargets(String targetsJson) {
        if (appLocked) {
            return;
        }
        List<DesktopPaneTarget> panes = new ArrayList<>();
        List<QuickDirTarget> dirs = new ArrayList<>();
        boolean connected = true;
        if (!TextUtils.isEmpty(targetsJson)) {
            try {
                JSONObject root = new JSONObject(targetsJson);
                connected = root.optBoolean("connected", true);
                JSONArray paneArr = root.optJSONArray("panes");
                if (paneArr != null) {
                    int n = Math.min(paneArr.length(), 10);
                    for (int i = 0; i < n; i++) {
                        JSONObject p = paneArr.optJSONObject(i);
                        if (p == null) {
                            continue;
                        }
                        panes.add(new DesktopPaneTarget(
                                p.optLong("id", 0L),
                                p.optString("label", ""),
                                p.optString("cwd", ""),
                                p.optBoolean("busy", false),
                                p.optBoolean("attaches", false),
                                p.optString("agent", ""),
                                p.optInt("splitCount", 1)));
                    }
                }
                JSONArray dirArr = root.optJSONArray("dirs");
                if (dirArr != null) {
                    int n = Math.min(dirArr.length(), 8);
                    for (int i = 0; i < n; i++) {
                        JSONObject d = dirArr.optJSONObject(i);
                        if (d == null) {
                            continue;
                        }
                        String path = d.optString("path", "");
                        String label = d.optString("label", "");
                        if (!path.isEmpty() && !label.isEmpty()) {
                            dirs.add(new QuickDirTarget(path, label));
                        }
                    }
                }
            } catch (Exception e) {
                Log.w(TAG, "failed to parse live desktop targets", e);
            }
        }
        livePaneTargets = panes;
        liveDirTargets = dirs;
        hostTransportConnected = connected;
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(() -> {
                svc.ensureBusySafeDefaultTarget();
                svc.refreshTargetChips();
            });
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
        OverlayActionsHelper.ParsedReply parsed = OverlayActionsHelper.parseReplySpotlight(reply);
        lastStatus = status != null ? status : "";
        lastReply = parsed.cleanText;
        if (parsed.spotlight != null) {
            lastSpotlight = parsed.spotlight;
        } else if (busy && TextUtils.isEmpty(parsed.cleanText)) {
            lastSpotlight = null;
        }
        lastBusy = busy;
        lastUnread = unread;
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(() -> {
                svc.pendingSpotlight = lastSpotlight;
                svc.refreshStatusUi();
            });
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

    static void deliverEnhanceResult(long reqId, String text, String error) {
        if (appLocked) {
            return;
        }
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(() -> svc.applyEnhanceResult(reqId, text, error));
        }
    }

    static void deliverHandoffResult(Context context, long reqId, boolean ok, String message) {
        if (appLocked) {
            return;
        }
        final Context appCtx = context != null
                ? context.getApplicationContext()
                : (instance != null ? instance.getApplicationContext() : null);
        MAIN.post(() -> {
            String toastText = ok
                    ? (!TextUtils.isEmpty(message) ? message : "Отправлено на комп")
                    : (!TextUtils.isEmpty(message) ? message : "Не удалось отправить на комп");
            if (appCtx != null) {
                Toast.makeText(appCtx, toastText, Toast.LENGTH_SHORT).show();
            }
            FloatingAssistantService svc = instance;
            if (svc != null && svc.cardVisible && svc.statusLineView != null && !ok) {
                svc.statusLineView.setText(toastText);
                svc.statusLineView.setTextColor(COL_ERROR);
                svc.statusLineView.setVisibility(View.VISIBLE);
            }
        });
    }

    static void deliverRecallEntries(long reqId, String entriesJson, String error) {
        if (appLocked) {
            return;
        }
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(() -> {
                if (svc.recallCard != null) {
                    svc.recallCard.deliverEntries(reqId, entriesJson, error);
                }
            });
        }
    }

    static void showSpotlightFromNative(float x, float y, float w, float h, String caption) {
        if (appLocked) {
            return;
        }
        lastSpotlight = new OverlayActionsHelper.SpotlightSpec(x, y, w, h, caption);
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(() -> {
                svc.pendingSpotlight = lastSpotlight;
                if (svc.spotlightController != null) {
                    svc.spotlightController.show(x, y, w, h, caption);
                }
                svc.refreshActionChips();
            });
        }
    }

    static void clearSpotlightFromNative() {
        lastSpotlight = null;
        FloatingAssistantService svc = instance;
        if (svc != null) {
            MAIN.post(() -> {
                svc.pendingSpotlight = null;
                if (svc.spotlightController != null) {
                    svc.spotlightController.dismissImmediate();
                }
                svc.refreshActionChips();
            });
        }
    }

    static void handoffToDesktop(
            Context context, String kind, String title, String text, String url, String prompt) {
        handoffToDesktopWithAttachments(
                context, kind, title, text, url, prompt, "auto", 0L, "", "", false, null, false);
    }

    static void handoffToDesktopWithAttachments(
            Context context,
            String kind,
            String title,
            String text,
            String url,
            String prompt,
            String targetMode,
            long targetPaneId,
            String targetCwd,
            String agent,
            boolean autoSubmit,
            List<String> imagePaths,
            boolean deleteSourceFiles) {
        if (appLocked || context == null) {
            return;
        }
        OutboxStore.enqueueAndSend(
                context,
                kind,
                title,
                text,
                url,
                prompt,
                targetMode,
                targetPaneId,
                targetCwd,
                agent,
                autoSubmit,
                imagePaths,
                deleteSourceFiles);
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

    static boolean isReducedMotion(Context context) {
        if (context == null) {
            return false;
        }
        try {
            return Settings.Global.getFloat(
                    context.getContentResolver(),
                    Settings.Global.ANIMATOR_DURATION_SCALE,
                    1f) == 0f;
        } catch (Throwable ignored) {
            return false;
        }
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
        openWithShare(context, sharedText, imagePaths, "", "");
    }

    static void openWithShare(
            Context context,
            String sharedText,
            ArrayList<String> imagePaths,
            String sourcePackage,
            String sourceTitle) {
        if (appLocked || !canDrawOverlays(context)) {
            return;
        }
        Intent intent = new Intent(context, FloatingAssistantService.class);
        intent.setAction(ACTION_OPEN_SHARE);
        intent.putExtra(EXTRA_SHARED_TEXT, sharedText != null ? sharedText : "");
        intent.putStringArrayListExtra(
                EXTRA_IMAGE_PATHS, imagePaths != null ? imagePaths : new ArrayList<>());
        if (sourcePackage != null && !sourcePackage.isEmpty()) {
            intent.putExtra(EXTRA_SOURCE_PACKAGE, sourcePackage);
        }
        if (sourceTitle != null && !sourceTitle.isEmpty()) {
            intent.putExtra(EXTRA_SOURCE_TITLE, sourceTitle);
        }
        try {
            context.startService(intent);
        } catch (Exception e) {
            Log.w(TAG, "failed to open overlay with share", e);
        }
    }

    static String sanitizeContextText(String raw, int maxChars) {
        return OverlayActionsHelper.sanitizeContextText(raw, maxChars);
    }

    static String buildContextJson(
            String packageName,
            String windowTitle,
            String focusedText,
            long timestampMs,
            boolean locked,
            boolean hasScreenshot,
            long targetPaneId,
            String targetLabel) {
        return OverlayActionsHelper.buildContextJson(
                packageName, windowTitle, focusedText, timestampMs,
                locked, hasScreenshot, targetPaneId, targetLabel);
    }

    /**
     * Captures structured non-secret target metadata when invoked from the Overlay Dot
     * ({@code packageName}, {@code windowTitle}, safely truncated {@code focusedText},
     * {@code timestampMs}). Fail-closed when app lock is active.
     */
    static String captureContextJson() {
        return captureContextJson(instance);
    }

    static String captureContextJson(Context context) {
        long now = System.currentTimeMillis();
        if (appLocked) {
            return buildContextJson("", "", "", now, true, false, 0L, "");
        }
        FloatingAssistantService svc = instance;
        if (svc == null) {
            String cached = lastCapturedContextJson;
            if (cached != null && !cached.isEmpty()) {
                return cached;
            }
            String pkg = (hostForeground && context != null) ? context.getPackageName() : "";
            return buildContextJson(pkg, "", "", now, false, false, 0L, "");
        }
        String snapshot = svc.snapshotLiveContextJson(context != null ? context : svc, now);
        lastCapturedContextJson = snapshot;
        return snapshot;
    }

    private String readNonSensitiveClipboardPreview(Context ctx) {
        if (ctx == null || appLocked) return "";
        try {
            ClipboardManager cm = ctx.getSystemService(ClipboardManager.class);
            if (cm == null || !cm.hasPrimaryClip()) return "";
            ClipDescription desc = cm.getPrimaryClipDescription();
            if (desc != null && desc.getExtras() != null
                    && desc.getExtras().getBoolean(ClipDescription.EXTRA_IS_SENSITIVE, false)) {
                return "";
            }
            ClipData clip = cm.getPrimaryClip();
            if (clip == null || clip.getItemCount() <= 0) return "";
            CharSequence cs = clip.getItemAt(0).getText();
            return cs != null ? cs.toString() : "";
        } catch (RuntimeException ignored) {
            return "";
        }
    }

    private String snapshotLiveContextJson(Context ctx, long nowMs) {
        if (appLocked) {
            return buildContextJson("", "", "", nowMs, true, false, 0L, "");
        }
        String pkg = pendingSourcePackage != null ? pendingSourcePackage : "";
        if (pkg.isEmpty() && hostForeground && ctx != null) {
            pkg = ctx.getPackageName();
        }
        String title = pendingWindowTitle != null ? pendingWindowTitle : "";
        if (title.isEmpty() && selectedTargetLabel != null && !selectedTargetLabel.isEmpty()) {
            title = selectedTargetLabel;
        }
        String focused = "";
        if (promptInput != null && promptInput.getText() != null) {
            focused = promptInput.getText().toString().trim();
        }
        if (focused.isEmpty() && pendingSharedText != null && !pendingSharedText.isEmpty()) {
            focused = pendingSharedText;
        }
        if (focused.isEmpty() && savedDraftText != null && !savedDraftText.isEmpty()) {
            focused = savedDraftText;
        }
        if (focused.isEmpty() && cardVisible) {
            focused = readNonSensitiveClipboardPreview(ctx);
        }
        boolean hasShot = !pendingImagePaths.isEmpty();
        return buildContextJson(
                pkg,
                title,
                focused,
                nowMs,
                false,
                hasShot,
                selectedTargetPaneId,
                selectedTargetLabel != null ? selectedTargetLabel : "");
    }

    private void refreshCapturedContextSnapshot() {
        if (appLocked) {
            lastCapturedContextJson = "";
            return;
        }
        lastCapturedContextJson = snapshotLiveContextJson(this, System.currentTimeMillis());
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
        spotlightController = new OverlaySpotlightView(this, wm);
        recallCard = new OverlayRecallCard(this, wm, new OverlayRecallCard.Callback() {
            @Override
            public void onSendToDesktop(OverlayRecallCard.RecallItem item) {
                if (appLocked || item == null) {
                    return;
                }
                String url = OverlayActionsHelper.extractFirstUrl(item.text);
                handoffToDesktop(
                        FloatingAssistantService.this,
                        "recall",
                        TextUtils.isEmpty(item.title) ? "Мелькнуло" : item.title,
                        item.text,
                        url,
                        "");
                syncDotVisibility();
            }

            @Override
            public void onDismissed() {
                syncDotVisibility();
            }
        });
        registerScreenOff();
        registerUserPresent();
        registerCaptureStateReceiver();
        OutboxStore.setStatusListener((status, delivered, pendingItems, pendingPhotos) -> {
            lastOutboxStatus = status != null ? status : "";
            lastOutboxDelivered = delivered;
            if (!TextUtils.isEmpty(lastOutboxStatus) && (delivered || pendingItems > 0)) {
                Toast.makeText(getApplicationContext(), lastOutboxStatus, Toast.LENGTH_SHORT).show();
            }
            refreshOutboxStatusUi();
        });
        ScreenCaptureService.ping(this);
        scheduleCaptureAutoRecover();
    }

    private void scheduleCaptureAutoRecover() {
        MAIN.postDelayed(() -> {
            if (instance != this || appLocked) {
                return;
            }
            if (ScreenCaptureService.canAutoRecover(this)) {
                ScreenCaptureService.recoverIfDetached(this, this::refreshComposerVisibility);
            }
        }, 450L);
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
        scheduleCaptureAutoRecover();
        if (ACTION_OPEN_SHARE.equals(action) && intent != null) {
            removeAutoScreenshotFile();
            String text = intent.getStringExtra(EXTRA_SHARED_TEXT);
            ArrayList<String> imgs = intent.getStringArrayListExtra(EXTRA_IMAGE_PATHS);
            String srcPkg = intent.getStringExtra(EXTRA_SOURCE_PACKAGE);
            String srcTitle = intent.getStringExtra(EXTRA_SOURCE_TITLE);
            pendingSharedText = text != null ? text : "";
            pendingSourcePackage = srcPkg != null ? srcPkg : "";
            pendingWindowTitle = srcTitle != null ? srcTitle : "";
            pendingImagePaths.clear();
            pendingIsScreenshot = false;
            if (imgs != null) {
                pendingImagePaths.addAll(imgs);
            }
            userPickedTarget = false;
            ensureBusySafeDefaultTarget();
            refreshCapturedContextSnapshot();
            showCard();
            refreshSharePreview();
            refreshTargetChips();
            refreshOutboxStatusUi();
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
        MAIN.removeCallbacks(dockIdleSleepRunnable);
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
        if (userPresentReceiver != null) {
            try {
                unregisterReceiver(userPresentReceiver);
            } catch (Exception ignored) {
            }
            userPresentReceiver = null;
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
                    LiveUpdate.onScreenOff(FloatingAssistantService.this);
                    boolean lockAfter = StencilActivity.isAppLockEnabledStatic(context);
                    if (lockAfter) {
                        appLocked = true;
                    }
                    // Unconditionally tear down ALL overlays, cancel animators, stop
                    // recording/FGS, and zero PCM/draft/recall/target memory on screen off.
                    MAIN.post(FloatingAssistantService.this::handleLocked);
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

    private void registerUserPresent() {
        if (userPresentReceiver != null) {
            return;
        }
        userPresentReceiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                if (intent != null && Intent.ACTION_USER_PRESENT.equals(intent.getAction())) {
                    MAIN.post(() -> {
                        if (!appLocked) {
                            OutboxStore.requestFlush(FloatingAssistantService.this, "user_present");
                        }
                        if (!appLocked && isEnabled(FloatingAssistantService.this)
                                && canDrawOverlays(FloatingAssistantService.this)
                                && !hostForeground) {
                            ensureDotMounted();
                            syncDotVisibility();
                        }
                    });
                }
            }
        };
        IntentFilter filter = new IntentFilter(Intent.ACTION_USER_PRESENT);
        if (Build.VERSION.SDK_INT >= 33) {
            registerReceiver(userPresentReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(userPresentReceiver, filter);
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
        MAIN.removeCallbacks(dockIdleSleepRunnable);
        if (voiceRecording || activeVoiceCaptureId != 0L) {
            long cid = activeVoiceCaptureId;
            boolean useFgs = voiceUsingFgs;
            voiceRecording = false;
            voicePaused = false;
            activeVoiceCaptureId = 0L;
            voiceUsingFgs = false;
            if (useFgs) {
                VoiceCaptureService.cancelOverlayCapture(cid);
            } else {
                VoiceRecorder.cancelOwned(VoiceRecorder.OWNER_OVERLAY, cid);
            }
        }
        voiceTranscribing = false;
        enhancing = false;
        activeEnhanceReqId = 0L;
        enhanceUndoAvailable = false;
        preEnhanceDraft = "";
        capturingScreen = false;
        savedDraftText = "";
        pendingSharedText = "";
        pendingSourcePackage = "";
        pendingWindowTitle = "";
        lastCapturedContextJson = "";
        pendingSpotlight = null;
        lastSpotlight = null;
        livePaneTargets = new ArrayList<>();
        liveDirTargets = new ArrayList<>();
        selectedTargetPaneId = 0L;
        selectedTargetCwd = "";
        selectedTargetLabel = "";
        userPickedTarget = false;
        deletePendingTempFiles();
        pendingImagePaths.clear();
        pendingIsScreenshot = false;
        teardownAllViews();
    }

    private void teardownAllViews() {
        if (spotlightController != null) {
            spotlightController.dismissImmediate();
        }
        if (recallCard != null) {
            recallCard.clearAndDismissImmediate();
        }
        dismissDockImmediate();
        dismissCardImmediate();
        hideDismissTarget();
        if (dotRoot != null && wm != null) {
            if (cornerMascot != null) {
                cornerMascot.pauseAnimations();
            }
            try {
                wm.removeView(dotRoot);
            } catch (Exception ignored) {
            }
            dotRoot = null;
            edgeHandle = null;
            cornerMascotShell = null;
            cornerMascotBg = null;
            cornerMascot = null;
            dotMascotMode = false;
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

    // ── Slim Edge Handle & Active Corner Mascot (over other apps) ────────────

    private boolean shouldShowCornerMascot() {
        return lastBusy || lastUnread;
    }

    private void ensureDotMounted() {
        if (dotRoot != null || wm == null || appLocked || !canDrawOverlays(this)) {
            return;
        }
        int handleW = dp(24);
        int handleH = dp(72);
        FrameLayout container = new FrameLayout(this);
        container.setClipChildren(false);
        container.setClipToPadding(false);

        DisplayMetrics dm = getResources().getDisplayMetrics();
        SharedPreferences sp = getSharedPreferences(PREFS, MODE_PRIVATE);
        dotOnRight = sp.getBoolean(PREF_DOT_RIGHT, true);
        float yRatio = sp.getFloat(PREF_DOT_Y, 0.36f);

        EdgeHandleView hv = new EdgeHandleView(this);
        hv.setSide(dotOnRight);
        hv.setStatus(lastBusy, lastUnread);
        container.addView(hv, new FrameLayout.LayoutParams(handleW, handleH, Gravity.CENTER));

        // Floating dark-glass corner mascot orb shown automatically while Carly
        // is thinking or has an unread reply so the user can return to the live
        // chat with a single tap.
        FrameLayout orb = new FrameLayout(this);
        GradientDrawable orbBg = new GradientDrawable();
        orbBg.setShape(GradientDrawable.OVAL);
        orbBg.setColor(COL_PILL_BG);
        orbBg.setStroke(Math.max(1, dp(1)), COL_HAIRLINE_CARD);
        orb.setBackground(orbBg);
        if (Build.VERSION.SDK_INT >= 21) {
            orb.setElevation(dpf(8));
        }
        MascotView cm = new MascotView(this, true);
        cm.setStatus(lastBusy, lastUnread);
        orb.addView(cm, new FrameLayout.LayoutParams(dp(42), dp(42), Gravity.CENTER));
        orb.setVisibility(View.GONE);
        container.addView(orb, new FrameLayout.LayoutParams(dp(50), dp(50), Gravity.CENTER));

        dotMascotMode = shouldShowCornerMascot();
        int winW = dotMascotMode ? dp(58) : handleW;
        int winH = dotMascotMode ? dp(58) : handleH;
        int edgeGap = dotMascotMode ? dp(10) : 0;
        int initX = dotOnRight ? (dm.widthPixels - winW - edgeGap) : edgeGap;
        int initY = Math.max(dp(72), Math.min(dm.heightPixels - dp(168), Math.round(dm.heightPixels * yRatio)));

        hv.setVisibility(dotMascotMode ? View.GONE : View.VISIBLE);
        orb.setVisibility(dotMascotMode ? View.VISIBLE : View.GONE);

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
            cornerMascotShell = orb;
            cornerMascotBg = orbBg;
            cornerMascot = cm;
            updateCornerMascotStroke();
        } catch (Exception e) {
            Log.w(TAG, "failed to attach edge handle", e);
        }
    }

    private void updateCornerMascotStroke() {
        if (cornerMascotBg == null) {
            return;
        }
        int strokeCol = lastUnread
                ? COL_DONE_BLUE_BORDER
                : (lastBusy ? COL_BUSY_BLUE_BORDER : COL_HAIRLINE_CARD);
        cornerMascotBg.setStroke(Math.max(1, dp(1)), strokeCol);
    }

    private void syncDotMode() {
        if (dotRoot == null || dotParams == null || wm == null) {
            return;
        }
        boolean wantMascot = shouldShowCornerMascot();
        if (cornerMascot != null) {
            cornerMascot.setStatus(lastBusy, !cardVisible && lastUnread);
        }
        updateCornerMascotStroke();
        if (wantMascot == dotMascotMode) {
            return;
        }
        dotMascotMode = wantMascot;
        if (edgeHandle != null) {
            edgeHandle.setVisibility(dotMascotMode ? View.GONE : View.VISIBLE);
        }
        if (cornerMascotShell != null) {
            cornerMascotShell.setVisibility(dotMascotMode ? View.VISIBLE : View.GONE);
        }
        if (!dotMascotMode && cornerMascot != null) {
            cornerMascot.pauseAnimations();
        }
        if (!dragging) {
            DisplayMetrics dm = getResources().getDisplayMetrics();
            int winW = dotMascotMode ? dp(58) : dp(24);
            int winH = dotMascotMode ? dp(58) : dp(72);
            int edgeGap = dotMascotMode ? dp(10) : 0;
            dotParams.width = winW;
            dotParams.height = winH;
            dotParams.x = dotOnRight ? (dm.widthPixels - winW - edgeGap) : edgeGap;
            dotParams.y = Math.max(dp(56), Math.min(dm.heightPixels - Math.max(dp(128), winH + dp(48)), dotParams.y));
            try {
                wm.updateViewLayout(dotRoot, dotParams);
            } catch (Exception ignored) {
            }
        }
        if (dotMascotMode && !cardVisible && !dockVisible && !hostForeground && !dictationOverlayActive) {
            MAIN.removeCallbacks(blinkLoop);
            MAIN.postDelayed(blinkLoop, 2600L);
        }
    }

    private void syncDotVisibility() {
        if (hostForeground || appLocked || dictationOverlayActive) {
            dismissDockImmediate();
        }
        syncDotMode();
        if (dotRoot == null) {
            return;
        }
        boolean recallOpen = recallCard != null && recallCard.isShowing();
        boolean show = !appLocked && !cardVisible && !dockVisible && !recallOpen
                && !hostForeground && !dictationOverlayActive;
        dotRoot.setVisibility(show ? View.VISIBLE : View.INVISIBLE);
        if (!show && cornerMascot != null) {
            cornerMascot.pauseAnimations();
        } else if (show && dotMascotMode && cornerMascot != null) {
            cornerMascot.setStatus(lastBusy, lastUnread);
        }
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
                    if (dotMascotMode && cornerMascot != null) {
                        cornerMascot.setEyeLook(dx * 0.25f, dy * 0.25f);
                    }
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
                if (cornerMascot != null) {
                    cornerMascot.resetEyeLook();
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
                if (cornerMascot != null) {
                    cornerMascot.resetEyeLook();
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
        int edgeGap = dotMascotMode ? dp(10) : 0;
        int targetX = snapRight ? (dm.widthPixels - dotW - edgeGap) : edgeGap;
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
     * Opens the compact {@code InlineFoldDock} capsule from the slim edge
     * handle, or jumps directly to the full Carly card when a Share payload or
     * unread reply is waiting.
     */
    private void openCardFromHandle() {
        if (appLocked || wm == null || !canDrawOverlays(this) || capturingScreen) {
            return;
        }
        refreshCapturedContextSnapshot();
        if (cardVisible && cardDialog != null && cardDialog.isShowing()) {
            showCard();
            return;
        }
        if (!pendingSharedText.isEmpty() || !pendingImagePaths.isEmpty() || lastBusy || lastUnread) {
            showCard();
            return;
        }
        showInlineFoldDock();
    }

    // ── Carly InlineFoldDock (floating dark-glass capsule with inline sub-modes)

    private void showInlineFoldDock() {
        if (appLocked || wm == null || !canDrawOverlays(this) || hostForeground || dictationOverlayActive) {
            return;
        }
        if (dockVisible && dockRoot != null) {
            resetDockIdleSleep();
            return;
        }
        dismissCardImmediate();
        dockExpandedGroup = DOCK_GROUP_NONE;

        FrameLayout outer = new FrameLayout(this);
        outer.setClipChildren(false);
        outer.setClipToPadding(false);
        outer.setPadding(dp(4), dp(8), dp(4), dp(10));
        outer.setOnTouchListener((v, ev) -> {
            if (ev.getActionMasked() == MotionEvent.ACTION_OUTSIDE) {
                hideInlineFoldDock();
                return true;
            }
            return false;
        });

        DockCapsuleView capsule = new DockCapsuleView(this);
        capsule.setPadding(dp(6), dp(5), dp(6), dp(5));

        HorizontalScrollView scroll = new HorizontalScrollView(this);
        scroll.setHorizontalScrollBarEnabled(false);
        scroll.setOverScrollMode(View.OVER_SCROLL_NEVER);
        scroll.setFillViewport(false);

        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(Gravity.CENTER_VERTICAL);
        scroll.addView(row, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_VERTICAL));
        capsule.addView(scroll, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_VERTICAL));

        outer.addView(capsule, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_VERTICAL));

        DisplayMetrics dm = getResources().getDisplayMetrics();
        SharedPreferences sp = getSharedPreferences(PREFS, MODE_PRIVATE);
        dotOnRight = sp.getBoolean(PREF_DOT_RIGHT, true);
        float yRatio = sp.getFloat(PREF_DOT_Y, 0.36f);
        int initY = Math.max(dp(56), Math.min(dm.heightPixels - dp(148), Math.round(dm.heightPixels * yRatio)));

        WindowManager.LayoutParams lp = new WindowManager.LayoutParams(
                WindowManager.LayoutParams.WRAP_CONTENT,
                WindowManager.LayoutParams.WRAP_CONTENT,
                overlayType(),
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                        | WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH
                        | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
                PixelFormat.TRANSLUCENT);
        lp.gravity = Gravity.TOP | Gravity.START;
        lp.x = dotOnRight ? Math.max(dp(8), dm.widthPixels - dp(280)) : dp(8);
        lp.y = initY;

        dockRoot = outer;
        dockParams = lp;
        dockCapsule = capsule;
        dockRow = row;
        dockVisible = true;

        rebuildDockContent(false);

        // Pre-measure exact capsule width before mounting so frame 0 never clips or jumps.
        int margin = dp(10);
        int maxAllowedW = Math.max(dp(180), dm.widthPixels - margin * 2);
        outer.measure(
                View.MeasureSpec.makeMeasureSpec(maxAllowedW, View.MeasureSpec.AT_MOST),
                View.MeasureSpec.makeMeasureSpec(dm.heightPixels, View.MeasureSpec.AT_MOST));
        int initW = Math.min(maxAllowedW, Math.max(dp(160), outer.getMeasuredWidth()));
        lp.x = dotOnRight ? Math.max(margin, dm.widthPixels - initW - margin) : margin;

        try {
            wm.addView(outer, lp);
            syncDotVisibility();
            outer.post(this::animateDockEntrance);
            MAIN.removeCallbacks(blinkLoop);
            MAIN.postDelayed(blinkLoop, 2400L);
            resetDockIdleSleep();
        } catch (Exception e) {
            Log.w(TAG, "failed to mount InlineFoldDock", e);
            dockRoot = null;
            dockParams = null;
            dockCapsule = null;
            dockRow = null;
            dockMascot = null;
            dockVisible = false;
            syncDotVisibility();
        }
    }

    private void animateDockEntrance() {
        if (dockCapsule == null) {
            return;
        }
        cancelDockAnim();
        if (isReducedMotion(this)) {
            dockCapsule.setAlpha(1f);
            dockCapsule.setScaleX(1f);
            dockCapsule.setScaleY(1f);
            return;
        }
        int w = Math.max(dp(180), dockCapsule.getWidth());
        int h = Math.max(dp(48), dockCapsule.getHeight());
        dockCapsule.setPivotX(dotOnRight ? w : 0f);
        dockCapsule.setPivotY(h * 0.5f);
        dockCapsule.setAlpha(0f);
        dockCapsule.setScaleX(0.56f);
        dockCapsule.setScaleY(0.86f);

        dockAnim = ValueAnimator.ofFloat(0f, 1f);
        dockAnim.setDuration(240L);
        dockAnim.setInterpolator(new OvershootInterpolator(1.05f));
        dockAnim.addUpdateListener(a -> {
            if (dockCapsule == null) {
                return;
            }
            float t = (Float) a.getAnimatedValue();
            float clamped = Math.max(0f, Math.min(1f, t));
            dockCapsule.setAlpha(Math.min(1f, clamped * 1.45f));
            dockCapsule.setScaleX(0.56f + 0.44f * t);
            dockCapsule.setScaleY(0.86f + 0.14f * t);
        });
        dockAnim.start();
    }

    private void hideInlineFoldDock() {
        if (!dockVisible || dockRoot == null) {
            dismissDockImmediate();
            return;
        }
        MAIN.removeCallbacks(dockIdleSleepRunnable);
        if (isReducedMotion(this) || dockCapsule == null) {
            dismissDockImmediate();
            syncDotVisibility();
            return;
        }
        cancelDockAnim();
        int w = Math.max(dp(180), dockCapsule.getWidth());
        int h = Math.max(dp(48), dockCapsule.getHeight());
        dockCapsule.setPivotX(dotOnRight ? w : 0f);
        dockCapsule.setPivotY(h * 0.5f);

        dockAnim = ValueAnimator.ofFloat(1f, 0f);
        dockAnim.setDuration(150L);
        dockAnim.setInterpolator(new DecelerateInterpolator());
        dockAnim.addUpdateListener(a -> {
            if (dockCapsule == null) {
                return;
            }
            float t = (Float) a.getAnimatedValue();
            dockCapsule.setAlpha(t);
            dockCapsule.setScaleX(0.62f + 0.38f * t);
            dockCapsule.setScaleY(0.88f + 0.12f * t);
        });
        dockAnim.addListener(new AnimatorListenerAdapter() {
            private boolean cancelled;

            @Override
            public void onAnimationCancel(Animator animation) {
                cancelled = true;
            }

            @Override
            public void onAnimationEnd(Animator animation) {
                if (!cancelled) {
                    dismissDockImmediate();
                    syncDotVisibility();
                }
            }
        });
        dockAnim.start();
    }

    private void dismissDockImmediate() {
        MAIN.removeCallbacks(dockIdleSleepRunnable);
        cancelDockAnim();
        if (dockMascot != null) {
            dockMascot.pauseAnimations();
        }
        if (dockRoot != null && wm != null) {
            try {
                wm.removeView(dockRoot);
            } catch (Exception ignored) {
            }
        }
        dockRoot = null;
        dockParams = null;
        dockCapsule = null;
        dockRow = null;
        dockMascot = null;
        dockVisible = false;
        dockExpandedGroup = DOCK_GROUP_NONE;
        dockDragging = false;
    }

    private void cancelDockAnim() {
        if (dockAnim != null) {
            dockAnim.cancel();
            dockAnim = null;
        }
    }

    private void resetDockIdleSleep() {
        MAIN.removeCallbacks(dockIdleSleepRunnable);
        if (dockMascot != null) {
            dockMascot.setSleeping(false);
        }
        if (dockVisible && !appLocked) {
            MAIN.postDelayed(dockIdleSleepRunnable, 11000L);
        }
    }

    private void setDockExpandedGroup(int group) {
        if (!dockVisible || dockRow == null) {
            return;
        }
        resetDockIdleSleep();
        dockExpandedGroup = (dockExpandedGroup == group) ? DOCK_GROUP_NONE : group;
        rebuildDockContent(true);
        // Reposition immediately before the next draw frame so expanded sub-capsules
        // never clip off the right screen edge and jump back a frame later.
        updateDockWindowAnchor();
    }

    private void updateDockWindowAnchor() {
        if (dockRoot == null || dockParams == null || wm == null) {
            return;
        }
        DisplayMetrics dm = getResources().getDisplayMetrics();
        int margin = dp(10);
        int maxAllowedW = Math.max(dp(180), dm.widthPixels - margin * 2);
        dockRoot.measure(
                View.MeasureSpec.makeMeasureSpec(maxAllowedW, View.MeasureSpec.AT_MOST),
                View.MeasureSpec.makeMeasureSpec(dm.heightPixels, View.MeasureSpec.AT_MOST));
        int w = Math.min(maxAllowedW, dockRoot.getMeasuredWidth());
        int h = dockRoot.getMeasuredHeight();
        if (w <= 0) {
            return;
        }
        int targetX;
        if (dockExpandedGroup != DOCK_GROUP_NONE || w >= dm.widthPixels - margin * 2 - dp(8)) {
            targetX = Math.max(margin, (dm.widthPixels - w) / 2);
        } else {
            targetX = dotOnRight ? Math.max(margin, dm.widthPixels - w - margin) : margin;
        }
        int clampedY = Math.max(dp(48), Math.min(dm.heightPixels - Math.max(dp(112), h + dp(40)), dockParams.y));
        dockParams.width = WindowManager.LayoutParams.WRAP_CONTENT;
        dockParams.x = targetX;
        dockParams.y = clampedY;
        try {
            wm.updateViewLayout(dockRoot, dockParams);
        } catch (Exception ignored) {
        }
    }

    private void rebuildDockContent(boolean animateInline) {
        if (dockRow == null) {
            return;
        }
        dockRow.removeAllViews();

        // 1. Living Carly mascot anchor (drag vertically, tap wakes/folds, long-press opens full card)
        MascotView mascot = new MascotView(this, false);
        mascot.setStatus(lastBusy, lastUnread);
        mascot.setOnTouchListener((v, ev) -> handleDockMascotTouch(ev));
        LinearLayout.LayoutParams mLp = new LinearLayout.LayoutParams(dp(34), dp(34));
        mLp.leftMargin = dp(2);
        mLp.rightMargin = dp(3);
        dockRow.addView(mascot, mLp);
        dockMascot = mascot;

        // When a parent tool expands its inline sub-capsule, fold away non-active
        // sibling icons so the capsule stays compact and never clips off narrow phones.
        if (dockExpandedGroup == DOCK_GROUP_SCREEN) {
            LinearLayout recess = buildInlineSubCapsule(
                    GlyphView.KIND_SCREEN,
                    animateInline,
                    new DockSubOption(GlyphView.KIND_TRANSLATE, "Перевод",
                            () -> captureScreenFromDock(
                                    "Переведи весь видимый текст и ключевую информацию на этом экране на естественный русский язык. Сохрани структуру, цифры, цены и названия. Без вступлений.")),
                    new DockSubOption(GlyphView.KIND_SUMMARY, "Суть",
                            () -> captureScreenFromDock(
                                    "Кратко объясни что сейчас на экране и что важно. Если на экране товар или факт с неочевидными характеристиками — проверь через web_search.")),
                    new DockSubOption(GlyphView.KIND_AGENT, "Цены",
                            () -> captureScreenFromDock(
                                    "Определи точную модель товара на экране и найди актуальные цены на российских площадках (Ozon, Wildberries, Яндекс Маркет, DNS, М.Видео, Avito) через web_search. Дай краткое сравнение разброса цен и отличий версий.")),
                    new DockSubOption(GlyphView.KIND_OCR, "Текст",
                            () -> captureScreenFromDock("Выпиши текст с экрана точно и без лишнего.")),
                    new DockSubOption(GlyphView.KIND_SCREEN, "Экран", () -> captureScreenFromDock(null)));
            dockRow.addView(recess, makeRecessLayoutParams());
            return;
        }
        if (dockExpandedGroup == DOCK_GROUP_REWRITE) {
            LinearLayout recess = buildInlineSubCapsule(
                    GlyphView.KIND_REWRITE,
                    animateInline,
                    new DockSubOption(GlyphView.KIND_REWRITE, "Правка",
                            () -> openCardWithRewritePreset("Исправь грамматику и стиль, сохранив смысл:\n")),
                    new DockSubOption(GlyphView.KIND_TRIM, "Короче",
                            () -> openCardWithRewritePreset("Сделай короче и яснее:\n")),
                    new DockSubOption(GlyphView.KIND_TRANSLATE, "EN",
                            () -> openCardWithRewritePreset("Переведи на естественный английский:\n")));
            dockRow.addView(recess, makeRecessLayoutParams());
            return;
        }
        if (dockExpandedGroup == DOCK_GROUP_AGENT) {
            DockSubOption[] agentOpts = new DockSubOption[modeLabels.length];
            for (int i = 0; i < modeLabels.length; i++) {
                final int idx = i;
                String lbl = TextUtils.isEmpty(modeLabels[i]) ? ("Mode " + i) : modeLabels[i];
                agentOpts[i] = new DockSubOption(0, lbl, () -> {
                    selectedMode = idx;
                    dismissDockImmediate();
                    showCard();
                });
            }
            LinearLayout recess = buildInlineSubCapsule(GlyphView.KIND_AGENT, animateInline, agentOpts);
            dockRow.addView(recess, makeRecessLayoutParams());
            return;
        }

        // 2. Voice quick action (direct dictation into Carly card)
        DockIconButton voiceBtn = new DockIconButton(
                this, GlyphView.KIND_MIC, COL_TEXT_PRIMARY, false, false);
        voiceBtn.setContentDescription("Голос");
        voiceBtn.setOnClickListener(v -> {
            resetDockIdleSleep();
            openCardAndStartVoice();
        });
        addDockSlot(voiceBtn);

        // 3. Screen parent tool
        int scrCol = ScreenCaptureService.isAvailable(this) ? COL_TEXT_PRIMARY : COL_TEXT_SECONDARY;
        DockIconButton scrBtn = new DockIconButton(this, GlyphView.KIND_SCREEN, scrCol, true, false);
        scrBtn.setContentDescription("Экран");
        scrBtn.setOnClickListener(v -> {
            if (dockMascot != null) {
                dockMascot.setEyeLook(4f, 0f);
            }
            setDockExpandedGroup(DOCK_GROUP_SCREEN);
        });
        addDockSlot(scrBtn);

        // 4. Rewrite parent tool
        DockIconButton rwBtn = new DockIconButton(this, GlyphView.KIND_REWRITE, COL_TEXT_PRIMARY, true, false);
        rwBtn.setContentDescription("Переписать");
        rwBtn.setOnClickListener(v -> {
            if (dockMascot != null) {
                dockMascot.setEyeLook(6f, 0f);
            }
            setDockExpandedGroup(DOCK_GROUP_REWRITE);
        });
        addDockSlot(rwBtn);

        // 5. Ask / Agent parent tool
        DockIconButton agBtn = new DockIconButton(this, GlyphView.KIND_AGENT, COL_TEXT_PRIMARY, true, false);
        agBtn.setContentDescription("Спросить / Агент");
        agBtn.setOnClickListener(v -> {
            if (dockMascot != null) {
                dockMascot.setEyeLook(8f, -1f);
            }
            setDockExpandedGroup(DOCK_GROUP_AGENT);
        });
        addDockSlot(agBtn);

        // 5b. Instant Recall ("Мелькнуло" — on-demand GET /v1/ring/recent, zero idle polling)
        DockIconButton recallBtn = new DockIconButton(this, GlyphView.KIND_RECALL, COL_ACCENT, false, false);
        recallBtn.setContentDescription("Мелькнуло");
        recallBtn.setOnClickListener(v -> openRecallFromOverlay());
        addDockSlot(recallBtn);

        // 6. PC quick jump (returns straight to Tern workspace)
        DockIconButton pcBtn = new DockIconButton(this, GlyphView.KIND_PC, COL_TEXT_SECONDARY, false, false);
        pcBtn.setContentDescription("ПК / Tern");
        pcBtn.setOnClickListener(v -> bringHostToFrontFromDock());
        addDockSlot(pcBtn);
    }

    private void addDockSlot(View btn) {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(dp(38), dp(38));
        lp.leftMargin = dp(1);
        lp.rightMargin = dp(1);
        dockRow.addView(btn, lp);
    }

    private LinearLayout.LayoutParams makeRecessLayoutParams() {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, dp(38));
        lp.leftMargin = dp(3);
        lp.rightMargin = dp(3);
        return lp;
    }

    private LinearLayout buildInlineSubCapsule(
            int parentGlyphKind, boolean animateInline, DockSubOption... options) {
        LinearLayout recess = new LinearLayout(this);
        recess.setOrientation(LinearLayout.HORIZONTAL);
        recess.setGravity(Gravity.CENTER_VERTICAL);
        recess.setPadding(dp(3), dp(3), dp(5), dp(3));

        GradientDrawable recessBg = new GradientDrawable();
        recessBg.setCornerRadius(dpf(19));
        recessBg.setColor(COL_DOCK_RECESS);
        recessBg.setStroke(Math.max(1, dp(1)), 0x1EFFFFFF);
        recess.setBackground(recessBg);

        // [×] fold sub-capsule back to compact dock
        FrameLayout closeSub = new FrameLayout(this);
        GlyphView xGlyph = new GlyphView(this, GlyphView.KIND_CLOSE, COL_TEXT_SECONDARY, dp(12));
        closeSub.addView(xGlyph, new FrameLayout.LayoutParams(dp(14), dp(14), Gravity.CENTER));
        closeSub.setOnClickListener(v -> setDockExpandedGroup(DOCK_GROUP_NONE));
        recess.addView(closeSub, new LinearLayout.LayoutParams(dp(28), dp(32)));

        // [Active parent pill] ember-coral pill echoing the selected fold tool
        FrameLayout activePill = new FrameLayout(this);
        GradientDrawable actBg = new GradientDrawable();
        actBg.setCornerRadius(dpf(13));
        actBg.setColor(COL_DOCK_ACTIVE_BG);
        activePill.setBackground(actBg);
        GlyphView parentGlyph = new GlyphView(this, parentGlyphKind, COL_SEND_INK, dp(15));
        activePill.addView(parentGlyph, new FrameLayout.LayoutParams(dp(18), dp(18), Gravity.CENTER));
        activePill.setOnClickListener(v -> setDockExpandedGroup(DOCK_GROUP_NONE));
        LinearLayout.LayoutParams apLp = new LinearLayout.LayoutParams(dp(32), dp(30));
        apLp.leftMargin = dp(1);
        apLp.rightMargin = dp(4);
        recess.addView(activePill, apLp);

        // [Inline sub-option chips]
        for (int i = 0; i < options.length; i++) {
            final DockSubOption opt = options[i];
            LinearLayout chip = new LinearLayout(this);
            chip.setOrientation(LinearLayout.HORIZONTAL);
            chip.setGravity(Gravity.CENTER_VERTICAL);
            chip.setPadding(dp(7), 0, dp(7), 0);
            GradientDrawable chipBg = new GradientDrawable();
            chipBg.setCornerRadius(dpf(13));
            chipBg.setColor(0x14FFFFFF);
            chip.setBackground(chipBg);

            if (opt.glyphKind != 0) {
                GlyphView g = new GlyphView(this, opt.glyphKind, COL_TEXT_PRIMARY, dp(13));
                LinearLayout.LayoutParams gLp = new LinearLayout.LayoutParams(dp(15), dp(15));
                gLp.rightMargin = dp(4);
                chip.addView(g, gLp);
            }
            TextView tv = new TextView(this);
            tv.setText(opt.label);
            tv.setTextColor(COL_TEXT_PRIMARY);
            tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f);
            tv.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
            tv.setIncludeFontPadding(false);
            tv.setMaxLines(1);
            chip.addView(tv);

            chip.setOnClickListener(v -> opt.action.run());
            LinearLayout.LayoutParams cLp = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, dp(28));
            if (i > 0) {
                cLp.leftMargin = dp(4);
            }
            recess.addView(chip, cLp);
        }

        if (animateInline && !isReducedMotion(this)) {
            recess.setAlpha(0f);
            recess.setScaleX(0.74f);
            recess.setScaleY(0.92f);
            recess.post(() -> {
                recess.setPivotX(dotOnRight ? recess.getWidth() : 0f);
                recess.setPivotY(recess.getHeight() * 0.5f);
                recess.animate()
                        .alpha(1f)
                        .scaleX(1f)
                        .scaleY(1f)
                        .setDuration(210L)
                        .setInterpolator(new OvershootInterpolator(0.85f))
                        .start();
            });
        }
        return recess;
    }

    private boolean handleDockMascotTouch(MotionEvent ev) {
        if (dockRoot == null || dockParams == null || wm == null) {
            return false;
        }
        int slop = dp(8);
        switch (ev.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                dockDownRawX = ev.getRawX();
                dockDownRawY = ev.getRawY();
                dockStartY = dockParams.y;
                dockDragging = false;
                if (dockMascot != null && dockMascot.isSleeping()) {
                    resetDockIdleSleep();
                }
                return true;
            case MotionEvent.ACTION_MOVE: {
                float dx = ev.getRawX() - dockDownRawX;
                float dy = ev.getRawY() - dockDownRawY;
                if (dockMascot != null) {
                    dockMascot.setEyeLook(dx * 0.25f, dy * 0.25f);
                }
                if (!dockDragging && Math.abs(dy) > slop) {
                    dockDragging = true;
                    resetDockIdleSleep();
                }
                if (dockDragging) {
                    DisplayMetrics dm = getResources().getDisplayMetrics();
                    int h = Math.max(dp(56), dockRoot.getHeight());
                    dockParams.y = Math.max(dp(48), Math.min(dm.heightPixels - h - dp(40), Math.round(dockStartY + dy)));
                    try {
                        wm.updateViewLayout(dockRoot, dockParams);
                    } catch (Exception ignored) {
                    }
                }
                return true;
            }
            case MotionEvent.ACTION_CANCEL:
                if (dockMascot != null) {
                    dockMascot.resetEyeLook();
                }
                dockDragging = false;
                return true;
            case MotionEvent.ACTION_UP:
                if (dockMascot != null) {
                    dockMascot.resetEyeLook();
                }
                if (dockDragging) {
                    DisplayMetrics dm = getResources().getDisplayMetrics();
                    float yRatio = (float) dockParams.y / Math.max(1, dm.heightPixels);
                    SharedPreferences sp = getSharedPreferences(PREFS, MODE_PRIVATE);
                    sp.edit().putFloat(PREF_DOT_Y, yRatio).apply();
                    if (dotParams != null) {
                        dotParams.y = dockParams.y;
                    }
                } else {
                    // Tapping Carly directly inside InlineFoldDock opens the Carly chat card
                    // (tapping outside the capsule dismisses the dock).
                    selectedMode = 0;
                    dismissDockImmediate();
                    showCard();
                }
                dockDragging = false;
                return true;
            default:
                return false;
        }
    }

    private void openRecallFromOverlay() {
        if (appLocked || recallCard == null || !canDrawOverlays(this)) {
            return;
        }
        dismissDockImmediate();
        if (cardVisible) {
            hideCard();
        }
        long reqId = NEXT_REQ_ID.getAndIncrement();
        recallCard.showLoading(reqId);
        syncDotVisibility();
        if (!StencilActivity.deliverOverlayRecallFetch(reqId)) {
            recallCard.deliverEntries(reqId, "[]", "Открой основное приложение один раз");
        }
    }

    private void openCardAndStartVoice() {
        dismissDockImmediate();
        showCard();
        MAIN.post(this::startVoiceCapture);
    }

    private void openCardWithRewritePreset(String prefix) {
        dismissDockImmediate();
        selectedMode = 0;
        if (!savedDraftText.isEmpty() && !savedDraftText.startsWith(prefix)) {
            savedDraftText = prefix + savedDraftText;
        } else if (savedDraftText.isEmpty()) {
            savedDraftText = prefix;
        }
        showCard();
        if (promptInput != null) {
            promptInput.requestFocus();
            promptInput.setSelection(promptInput.getText().length());
        }
    }

    private void bringHostToFrontFromDock() {
        dismissDockImmediate();
        syncDotVisibility();
        Intent open = new Intent(this, StencilActivity.class);
        open.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK
                | Intent.FLAG_ACTIVITY_REORDER_TO_FRONT
                | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        try {
            startActivity(open);
        } catch (Exception e) {
            Log.w(TAG, "failed to bring Tern host to front from InlineFoldDock", e);
        }
    }

    /**
     * Captures an unobstructed screenshot from the InlineFoldDock preserving
     * exact {@link ScreenCaptureService} IPC and fail-closed keyguard checks.
     * When {@code autoPrompt} is non-empty, submits directly to Carly and opens
     * the card to stream the answer; otherwise attaches the screenshot for
     * manual prompt input.
     */
    private void captureScreenFromDock(String autoPrompt) {
        if (appLocked || capturingScreen) {
            return;
        }
        if (!ScreenCaptureService.isAvailable(this)) {
            if (ScreenCaptureService.canAutoRecover(this)) {
                capturingScreen = true;
                ScreenCaptureService.recoverIfDetached(this, () -> {
                    capturingScreen = false;
                    if (appLocked) {
                        return;
                    }
                    if (ScreenCaptureService.isAvailable(this)) {
                        captureScreenFromDock(autoPrompt);
                    } else {
                        openCaptureSettingsFromDock();
                    }
                });
                return;
            }
            openCaptureSettingsFromDock();
            return;
        }
        capturingScreen = true;
        removeAutoScreenshotFile();
        dismissDockImmediate();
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
                selectedMode = 0;
                showCard();
                if (!TextUtils.isEmpty(path) && !TextUtils.isEmpty(autoPrompt)) {
                    if (promptInput != null) {
                        promptInput.setText(autoPrompt);
                        submitOverlayPrompt();
                    }
                } else if (TextUtils.isEmpty(path) && !TextUtils.isEmpty(err) && statusLineView != null) {
                    statusLineView.setText("rate_limited".equals(err)
                            ? "Подожди секунду перед новым снимком"
                            : err);
                    statusLineView.setTextColor(COL_ERROR);
                    statusLineView.setVisibility(View.VISIBLE);
                }
            });
        }, 90L);
    }

    private void openCaptureSettingsFromDock() {
        String name = (modeLabels != null && modeLabels.length > 0 && !TextUtils.isEmpty(modeLabels[0]))
                ? modeLabels[0]
                : "Assistant";
        boolean enabledInSettings = ScreenCaptureService.isEnabledInSettings(this);
        String toastMsg = enabledInSettings
                ? "Перевключи «Экран для " + name + "» (выкл/вкл) — система отцепила сервис"
                : "Включи «Экран для " + name + "» в Спец. возможностях";
        dismissDockImmediate();
        syncDotVisibility();
        Toast.makeText(this, toastMsg, Toast.LENGTH_LONG).show();
        ScreenCaptureService.openSettings(this);
    }

    private static final class DockSubOption {
        final int glyphKind;
        final String label;
        final Runnable action;

        DockSubOption(int glyphKind, String label, Runnable action) {
            this.glyphKind = glyphKind;
            this.label = label;
            this.action = action;
        }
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
            if (ScreenCaptureService.canAutoRecover(this)) {
                capturingScreen = true;
                ScreenCaptureService.recoverIfDetached(this, () -> {
                    capturingScreen = false;
                    if (appLocked) {
                        return;
                    }
                    if (ScreenCaptureService.isAvailable(this)) {
                        captureScreenFromCard();
                    } else {
                        openCaptureSettingsFromCard();
                    }
                });
                return;
            }
            openCaptureSettingsFromCard();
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

    private void openCaptureSettingsFromCard() {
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
    }

    // ── Expanded Bottom Glass Card (Dialog with real API 31+ Window Blur) ───

    private void showCard() {
        if (appLocked || wm == null || !canDrawOverlays(this)) {
            return;
        }
        refreshCapturedContextSnapshot();
        dismissDockImmediate();
        MAIN.removeCallbacks(autoCollapseRunnable);
        lastUnread = false;
        if (edgeHandle != null) {
            edgeHandle.setStatus(lastBusy, false);
        }
        if (cardVisible && cardDialog != null && cardDialog.isShowing()) {
            refreshHeaderAndMenu();
            refreshStatusUi();
            refreshSharePreview();
            refreshTargetChips();
            refreshOutboxStatusUi();
            refreshActionChips();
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

            OverlayActionsHelper.applyCardWindowSurface(this, w, wm, 28f);
            w.addFlags(WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                    | WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH);
            WindowManager.LayoutParams lp = w.getAttributes();
            lp.type = overlayType();
            lp.width = cardWidth;
            lp.height = WindowManager.LayoutParams.WRAP_CONTENT;
            lp.gravity = Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL;
            lp.y = dp(14);
            lp.softInputMode = WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE;
            if (Build.VERSION.SDK_INT >= 30) {
                lp.setFitInsetsTypes(WindowInsets.Type.statusBars()
                        | WindowInsets.Type.navigationBars()
                        | WindowInsets.Type.ime());
                lp.setFitInsetsSides(WindowInsets.Side.all());
                lp.setFitInsetsIgnoringVisibility(false);
                // Keep DecorView padding at 0 so the 28dp rounded Window background hugs
                // cardRoot cleanly without inflating a blank bottom bar for navigation insets.
                w.setDecorFitsSystemWindows(false);
            }
            w.setAttributes(lp);
            cardImeLiftY = 0;
            cardLatestInsets = null;
            View decor = w.getDecorView();
            if (decor != null) {
                decor.setPadding(0, 0, 0, 0);
                decor.setOnApplyWindowInsetsListener((v, insets) -> {
                    v.setPadding(0, 0, 0, 0);
                    cardLatestInsets = insets;
                    scheduleCardImeSync();
                    if (Build.VERSION.SDK_INT >= 30) {
                        return WindowInsets.CONSUMED;
                    }
                    return insets.consumeSystemWindowInsets();
                });
                if (Build.VERSION.SDK_INT >= 30) {
                    decor.setWindowInsetsAnimationCallback(
                            new WindowInsetsAnimation.Callback(
                                    WindowInsetsAnimation.Callback.DISPATCH_MODE_CONTINUE_ON_SUBTREE) {
                                @Override
                                public WindowInsets onProgress(
                                        WindowInsets insets,
                                        List<WindowInsetsAnimation> runningAnimations) {
                                    syncCardImeOffset();
                                    return insets;
                                }

                                @Override
                                public void onEnd(WindowInsetsAnimation animation) {
                                    scheduleCardImeSync();
                                }
                            });
                }
                cardImeLayoutListener = this::syncCardImeOffset;
                decor.getViewTreeObserver().addOnGlobalLayoutListener(cardImeLayoutListener);
            }
        }

        try {
            dlg.show();
            cardDialog = dlg;
            cardVisible = true;
            syncDotVisibility();
            scheduleCardImeSync();
            MAIN.removeCallbacks(blinkLoop);
            MAIN.postDelayed(blinkLoop, 2200L);
            if (!savedDraftText.isEmpty() && promptInput != null) {
                promptInput.setText(savedDraftText);
                promptInput.setSelection(savedDraftText.length());
            }
            refreshHeaderAndMenu();
            refreshStatusUi();
            refreshSharePreview();
            refreshTargetChips();
            refreshOutboxStatusUi();
            refreshActionChips();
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
        MAIN.removeCallbacks(cardImeSyncRunnable);
        setCardKeepScreenOn(false);
        if (cardDialog != null) {
            try {
                Window w = cardDialog.getWindow();
                View decor = w != null ? w.getDecorView() : null;
                if (decor != null && cardImeLayoutListener != null) {
                    decor.getViewTreeObserver().removeOnGlobalLayoutListener(cardImeLayoutListener);
                }
            } catch (Exception ignored) {
            }
            try {
                if (cardDialog.isShowing()) {
                    cardDialog.dismiss();
                }
            } catch (Exception ignored) {
            }
            cardDialog = null;
        }
        cardImeLayoutListener = null;
        cardLatestInsets = null;
        cardImeLiftY = 0;
        cardRoot = null;
        cardVisible = false;
        modeMenuOpen = false;
    }

    private int getRealScreenHeight() {
        if (Build.VERSION.SDK_INT >= 30 && wm != null) {
            try {
                return wm.getCurrentWindowMetrics().getBounds().height();
            } catch (Throwable ignored) {
            }
        }
        DisplayMetrics dm = getResources().getDisplayMetrics();
        return dm.heightPixels;
    }

    private void scheduleCardImeSync() {
        MAIN.removeCallbacks(cardImeSyncRunnable);
        MAIN.post(cardImeSyncRunnable);
        MAIN.postDelayed(cardImeSyncRunnable, 120L);
        MAIN.postDelayed(cardImeSyncRunnable, 320L);
    }

    /**
     * Closed-loop IME inset lifting for the {@code TYPE_APPLICATION_OVERLAY} card.
     * On HyperOS / Android 14–16, {@code SOFT_INPUT_ADJUST_RESIZE} on a {@code WRAP_CONTENT}
     * overlay dialog is often ignored so the soft keyboard draws over the card. We compare
     * the card's actual on-screen bottom against {@code screenHeight - imeBottom} and lift
     * {@code lp.y} only by the remaining overlap (zero double-lift if WM already moved it).
     */
    private void syncCardImeOffset() {
        if (!cardVisible || cardDialog == null || !cardDialog.isShowing()) {
            return;
        }
        Window w = cardDialog.getWindow();
        if (w == null) {
            return;
        }
        View decor = w.getDecorView();
        if (decor == null || !decor.isAttachedToWindow()) {
            return;
        }
        if (decor.getPaddingLeft() != 0 || decor.getPaddingTop() != 0
                || decor.getPaddingRight() != 0 || decor.getPaddingBottom() != 0) {
            decor.setPadding(0, 0, 0, 0);
        }
        if (!decor.isLaidOut() || decor.getHeight() <= 0) {
            return;
        }
        int screenH = getRealScreenHeight();
        int statusTop = dp(32);
        int navBottom = 0;
        int imeBottom = 0;
        if (Build.VERSION.SDK_INT >= 30) {
            if (cardLatestInsets != null) {
                imeBottom = Math.max(imeBottom, cardLatestInsets.getInsets(WindowInsets.Type.ime()).bottom);
                navBottom = Math.max(navBottom, cardLatestInsets.getInsets(WindowInsets.Type.navigationBars()).bottom);
                statusTop = Math.max(statusTop, cardLatestInsets.getInsets(WindowInsets.Type.statusBars()).top);
            }
            WindowInsets rootInsets = decor.getRootWindowInsets();
            if (rootInsets != null) {
                imeBottom = Math.max(imeBottom, rootInsets.getInsets(WindowInsets.Type.ime()).bottom);
                navBottom = Math.max(navBottom, rootInsets.getInsets(WindowInsets.Type.navigationBars()).bottom);
                statusTop = Math.max(statusTop, rootInsets.getInsets(WindowInsets.Type.statusBars()).top);
            }
            if (wm != null) {
                try {
                    WindowInsets wmInsets = wm.getCurrentWindowMetrics().getWindowInsets();
                    if (wmInsets != null) {
                        imeBottom = Math.max(imeBottom, wmInsets.getInsets(WindowInsets.Type.ime()).bottom);
                        navBottom = Math.max(navBottom, wmInsets.getInsets(WindowInsets.Type.navigationBars()).bottom);
                        statusTop = Math.max(statusTop, wmInsets.getInsets(WindowInsets.Type.statusBars()).top);
                    }
                } catch (Throwable ignored) {
                }
            }
        }
        Rect vis = new Rect();
        decor.getWindowVisibleDisplayFrame(vis);
        if (vis.bottom > 0 && screenH > vis.bottom) {
            int visGap = screenH - vis.bottom;
            if (visGap > dp(120)) {
                imeBottom = Math.max(imeBottom, visGap);
            }
        }

        int[] loc = new int[2];
        decor.getLocationOnScreen(loc);
        int cardH = decor.getHeight();
        if (cardH <= 0 && cardRoot != null) {
            cardH = cardRoot.getMeasuredHeight();
        }
        if (cardH <= 0) {
            cardH = dp(160);
        }

        WindowManager.LayoutParams lp = w.getAttributes();
        int baseY = dp(14);
        int bottomInset = imeBottom > 0 ? imeBottom : navBottom;
        int gap = imeBottom > 0 ? dp(10) : dp(12);
        int desiredBottom = screenH - bottomInset - gap;
        int currentBottom = loc[1] + cardH;
        int overlap = currentBottom - desiredBottom;
        int maxLift = Math.max(0, screenH - statusTop - cardH - dp(24));
        int nextLift = Math.max(0, Math.min(maxLift, cardImeLiftY + overlap));
        if (Math.abs(nextLift - cardImeLiftY) > dp(2)
                || (nextLift == 0 && cardImeLiftY != 0)
                || lp.y != baseY + cardImeLiftY) {
            cardImeLiftY = nextLift;
            lp.y = baseY + cardImeLiftY;
            try {
                w.setAttributes(lp);
            } catch (Exception ignored) {
            }
        }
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

        // Compact on-demand "Мелькнуло" recall button (zero idle polling)
        FrameLayout recallHit = new FrameLayout(this);
        FrameLayout recallCircle = new FrameLayout(this);
        GradientDrawable recallBg = new GradientDrawable();
        recallBg.setShape(GradientDrawable.OVAL);
        recallBg.setColor(COL_SUB_SURFACE);
        recallCircle.setBackground(recallBg);
        GlyphView recallGlyph = new GlyphView(this, GlyphView.KIND_RECALL, COL_ACCENT, dp(13));
        recallCircle.addView(recallGlyph, new FrameLayout.LayoutParams(dp(15), dp(15), Gravity.CENTER));
        recallHit.addView(recallCircle, new FrameLayout.LayoutParams(dp(28), dp(28), Gravity.CENTER));
        recallHit.setContentDescription("Мелькнуло");
        recallHit.setOnClickListener(v -> openRecallFromOverlay());
        head.addView(recallHit, new LinearLayout.LayoutParams(dp(40), dp(44)));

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

        // ── 4. Share Attachment Preview (up to 4 thumbnails + link, GONE when empty)
        sharePreviewBox = new LinearLayout(this);
        sharePreviewBox.setOrientation(LinearLayout.VERTICAL);
        sharePreviewBox.setPadding(dp(8), dp(8), dp(6), dp(8));
        GradientDrawable shBg = new GradientDrawable();
        shBg.setCornerRadius(dpf(16));
        shBg.setColor(COL_SUB_SURFACE);
        sharePreviewBox.setBackground(shBg);

        LinearLayout shTopRow = new LinearLayout(this);
        shTopRow.setOrientation(LinearLayout.HORIZONTAL);
        shTopRow.setGravity(Gravity.CENTER_VERTICAL);

        shareThumbView = new ImageView(this);
        shareThumbView.setScaleType(ImageView.ScaleType.CENTER_CROP);
        shareThumbView.setClipToOutline(true);
        GradientDrawable thumbOutline = new GradientDrawable();
        thumbOutline.setCornerRadius(dpf(11));
        thumbOutline.setColor(0xFF282C36);
        shareThumbView.setBackground(thumbOutline);
        LinearLayout.LayoutParams thLp = new LinearLayout.LayoutParams(dp(50), dp(50));
        thLp.rightMargin = dp(10);
        shTopRow.addView(shareThumbView, thLp);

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
        shTopRow.addView(shMeta, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        FrameLayout clearShareHit = new FrameLayout(this);
        GlyphView clearX = new GlyphView(this, GlyphView.KIND_CLOSE, COL_TEXT_SECONDARY, dp(12));
        clearShareHit.addView(clearX, new FrameLayout.LayoutParams(dp(14), dp(14), Gravity.CENTER));
        clearShareHit.setOnClickListener(v -> {
            pendingSharedText = "";
            deletePendingTempFiles();
            pendingImagePaths.clear();
            pendingIsScreenshot = false;
            refreshSharePreview();
            refreshTargetChips();
            refreshComposerVisibility();
        });
        shTopRow.addView(clearShareHit, new LinearLayout.LayoutParams(dp(36), dp(36)));
        sharePreviewBox.addView(shTopRow, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        shareThumbsScroll = new HorizontalScrollView(this);
        shareThumbsScroll.setHorizontalScrollBarEnabled(false);
        shareThumbsRow = new LinearLayout(this);
        shareThumbsRow.setOrientation(LinearLayout.HORIZONTAL);
        shareThumbsRow.setGravity(Gravity.CENTER_VERTICAL);
        shareThumbsScroll.addView(shareThumbsRow);
        LinearLayout.LayoutParams stripLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        stripLp.topMargin = dp(8);
        shareThumbsScroll.setVisibility(View.GONE);
        sharePreviewBox.addView(shareThumbsScroll, stripLp);

        LinearLayout.LayoutParams shBoxLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        shBoxLp.bottomMargin = dp(8);
        sharePreviewBox.setVisibility(View.GONE);
        root.addView(sharePreviewBox, shBoxLp);

        // ── 4a. Live Desktop Target Chips (busy-safe default + live tabs + dirs)
        targetChipsScroll = new HorizontalScrollView(this);
        targetChipsScroll.setHorizontalScrollBarEnabled(false);
        targetChipsRow = new LinearLayout(this);
        targetChipsRow.setOrientation(LinearLayout.HORIZONTAL);
        targetChipsRow.setGravity(Gravity.CENTER_VERTICAL);
        targetChipsRow.setPadding(dp(2), 0, dp(2), dp(8));
        targetChipsScroll.addView(targetChipsRow);
        targetChipsScroll.setVisibility(View.GONE);
        root.addView(targetChipsScroll, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        // ── 4a2. Outbox Delivery Status Pill ("В очереди · 3 фото сохранены" -> "Доставлено ✓")
        outboxStatusView = new TextView(this);
        outboxStatusView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        outboxStatusView.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        outboxStatusView.setIncludeFontPadding(false);
        outboxStatusView.setPadding(dp(10), dp(4), dp(10), dp(6));
        outboxStatusView.setVisibility(View.GONE);
        root.addView(outboxStatusView, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        // ── 4b. Calm Quick-Action Chips Row ("Суть" / "На комп" / "Ответить" / "Показать")
        actionChipsRow = new LinearLayout(this);
        actionChipsRow.setOrientation(LinearLayout.HORIZONTAL);
        actionChipsRow.setGravity(Gravity.CENTER_VERTICAL);
        actionChipsRow.setPadding(dp(2), 0, dp(2), dp(8));
        actionChipsRow.setVisibility(View.GONE);
        root.addView(actionChipsRow, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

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
        promptInput.setOnFocusChangeListener((v, hasFocus) -> scheduleCardImeSync());
        promptInput.setOnClickListener(v -> scheduleCardImeSync());
        promptInput.addTextChangedListener(new TextWatcher() {
            @Override
            public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
            @Override
            public void onTextChanged(CharSequence s, int start, int before, int count) {
                if (!suppressingDraftWatcher) {
                    enhanceUndoAvailable = false;
                    if (enhancing) {
                        enhancing = false;
                        activeEnhanceReqId = 0L;
                    }
                }
                refreshComposerVisibility();
            }
            @Override
            public void afterTextChanged(Editable s) {}
        });
        textComposerRow.addView(
                promptInput,
                new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        enhanceBtn = new FrameLayout(this);
        enhanceGlyph = new GlyphView(this, GlyphView.KIND_SPARKLE, COL_TEXT_SECONDARY, dp(17));
        enhanceBtn.addView(enhanceGlyph, new FrameLayout.LayoutParams(dp(20), dp(20), Gravity.CENTER));
        enhanceBtn.setContentDescription("Улучшить");
        enhanceBtn.setOnClickListener(v -> triggerInlineEnhanceOrUndo());
        enhanceBtn.setVisibility(View.GONE);
        textComposerRow.addView(enhanceBtn, new LinearLayout.LayoutParams(dp(36), dp(38)));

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
                        refreshTargetChips();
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
            String draft = promptInput.getText().toString().trim();
            boolean hasDraft = !draft.isEmpty()
                    || !pendingSharedText.isEmpty()
                    || !pendingImagePaths.isEmpty();
            sendBtn.setVisibility(hasDraft ? View.VISIBLE : View.GONE);
            if (enhanceBtn != null && enhanceGlyph != null) {
                boolean showEnhance = !voiceRecording && !voiceTranscribing
                        && (enhanceUndoAvailable || enhancing || draft.length() >= 3);
                enhanceBtn.setVisibility(showEnhance ? View.VISIBLE : View.GONE);
                if (enhanceUndoAvailable) {
                    enhanceGlyph.setKind(GlyphView.KIND_UNDO);
                    enhanceGlyph.setColor(COL_ACCENT);
                    enhanceBtn.setContentDescription("Вернуть исходный текст");
                } else {
                    enhanceGlyph.setKind(GlyphView.KIND_SPARKLE);
                    enhanceGlyph.setColor(enhancing ? COL_ACCENT : COL_TEXT_SECONDARY);
                    enhanceBtn.setContentDescription("Улучшить");
                }
            }
        }
        if (screenGlyph != null) {
            int col = pendingIsScreenshot
                    ? COL_ACCENT
                    : (ScreenCaptureService.isAvailable(this) ? COL_TEXT_PRIMARY : COL_PLACEHOLDER);
            screenGlyph.setColor(col);
        }
        refreshActionChips();
    }

    private void refreshActionChips() {
        if (actionChipsRow == null) {
            return;
        }
        actionChipsRow.removeAllViews();
        if (voiceRecording || voiceTranscribing) {
            actionChipsRow.setVisibility(View.GONE);
            return;
        }
        boolean hasContext = !TextUtils.isEmpty(pendingSharedText)
                || !pendingImagePaths.isEmpty()
                || !TextUtils.isEmpty(lastReply);
        boolean hasSpotlight = pendingSpotlight != null;
        if (!hasContext && !hasSpotlight) {
            actionChipsRow.setVisibility(View.GONE);
            return;
        }

        if (hasSpotlight) {
            TextView showChip = OverlayActionsHelper.makeActionChip(this, "Показать", true, () -> {
                OverlayActionsHelper.SpotlightSpec sp = pendingSpotlight;
                if (sp != null && spotlightController != null) {
                    spotlightController.show(sp.x, sp.y, sp.w, sp.h, sp.caption);
                    hideCard();
                }
            });
            addActionChipView(showChip, false);
        }

        if (!hasSpotlight) {
            TextView essenceChip = OverlayActionsHelper.makeActionChip(this, "Суть", false, () -> {
                selectedMode = 0;
                if (!TextUtils.isEmpty(pendingSharedText) || !pendingImagePaths.isEmpty()) {
                    if (promptInput != null) {
                        setPromptProgrammatically("Дай краткую суть без лишних вступлений.");
                    }
                    submitOverlayPrompt();
                } else if (!TextUtils.isEmpty(lastReply)) {
                    if (promptInput != null) {
                        setPromptProgrammatically("Сократи это до 2–3 главных пунктов.");
                    }
                    submitOverlayPrompt();
                } else {
                    captureScreenFromCard();
                }
            });
            addActionChipView(essenceChip, false);

            TextView pcChip = OverlayActionsHelper.makeActionChip(this, "На комп", true, this::triggerHandoffFromCard);
            addActionChipView(pcChip, true);
        } else {
            TextView pcChip = OverlayActionsHelper.makeActionChip(this, "На комп", false, this::triggerHandoffFromCard);
            addActionChipView(pcChip, true);
        }

        TextView replyChip = OverlayActionsHelper.makeActionChip(this, "Ответить", false, () -> {
            if (promptInput != null) {
                promptInput.requestFocus();
                InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
                if (imm != null) {
                    imm.showSoftInput(promptInput, InputMethodManager.SHOW_IMPLICIT);
                }
                scheduleCardImeSync();
            }
        });
        addActionChipView(replyChip, true);

        actionChipsRow.setVisibility(View.VISIBLE);
    }

    private void addActionChipView(TextView chip, boolean addLeftMargin) {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        if (addLeftMargin) {
            lp.leftMargin = dp(8);
        }
        actionChipsRow.addView(chip, lp);
    }

    private void setPromptProgrammatically(String text) {
        if (promptInput == null) {
            return;
        }
        suppressingDraftWatcher = true;
        try {
            promptInput.setText(text);
            promptInput.setSelection(promptInput.getText().length());
            savedDraftText = text;
        } finally {
            suppressingDraftWatcher = false;
        }
    }

    private void triggerInlineEnhanceOrUndo() {
        if (appLocked || promptInput == null) {
            return;
        }
        if (enhanceUndoAvailable) {
            enhanceUndoAvailable = false;
            setPromptProgrammatically(preEnhanceDraft);
            preEnhanceDraft = "";
            refreshComposerVisibility();
            return;
        }
        if (enhancing) {
            return;
        }
        String raw = promptInput.getText().toString().trim();
        if (raw.length() < 3) {
            return;
        }
        preEnhanceDraft = promptInput.getText().toString();
        long reqId = NEXT_REQ_ID.getAndIncrement();
        activeEnhanceReqId = reqId;
        enhancing = true;
        refreshComposerVisibility();
        if (statusLineView != null) {
            statusLineView.setText("Улучшаю…");
            statusLineView.setTextColor(COL_PLACEHOLDER);
            statusLineView.setVisibility(View.VISIBLE);
        }
        String rewriteMode = selectedMode == 0 ? "ru_chat" : "code_prompt";
        String recentSummary = !TextUtils.isEmpty(pendingSharedText)
                ? pendingSharedText.trim()
                : (!TextUtils.isEmpty(lastReply) ? lastReply.trim() : "");
        if (recentSummary.length() > 280) {
            recentSummary = recentSummary.substring(0, 280);
        }
        if (!StencilActivity.deliverOverlayEnhance(reqId, raw, rewriteMode, recentSummary)) {
            enhancing = false;
            activeEnhanceReqId = 0L;
            refreshComposerVisibility();
            if (statusLineView != null) {
                statusLineView.setText("Открой основное приложение один раз");
                statusLineView.setTextColor(COL_ERROR);
                statusLineView.setVisibility(View.VISIBLE);
            }
        }
    }

    private void applyEnhanceResult(long reqId, String text, String error) {
        if (!enhancing || reqId != activeEnhanceReqId) {
            return;
        }
        enhancing = false;
        activeEnhanceReqId = 0L;
        if (!TextUtils.isEmpty(error) || TextUtils.isEmpty(text)) {
            refreshComposerVisibility();
            if (statusLineView != null) {
                statusLineView.setText(!TextUtils.isEmpty(error) ? error : "Не удалось улучшить");
                statusLineView.setTextColor(COL_ERROR);
                statusLineView.setVisibility(View.VISIBLE);
            }
            return;
        }
        enhanceUndoAvailable = true;
        setPromptProgrammatically(text.trim());
        if (statusLineView != null && "Улучшаю…".equals(statusLineView.getText().toString())) {
            statusLineView.setVisibility(View.GONE);
        }
        refreshComposerVisibility();
    }

    private void ensureBusySafeDefaultTarget() {
        if (userPickedTarget) {
            if ("pane".equals(selectedTargetMode) && selectedTargetPaneId != 0L) {
                for (DesktopPaneTarget p : livePaneTargets) {
                    if (p.id == selectedTargetPaneId && p.busy) {
                        selectedTargetMode = "new_tab";
                        selectedTargetPaneId = 0L;
                        selectedTargetCwd = p.cwd;
                        selectedTargetLabel = "+ Таб · " + shortDirLabel(p.cwd);
                        break;
                    }
                }
            }
            return;
        }
        String defaultCwd = "";
        String defaultLabel = "~";
        for (DesktopPaneTarget p : livePaneTargets) {
            if (!p.cwd.isEmpty()) {
                defaultCwd = p.cwd;
                defaultLabel = shortDirLabel(p.cwd);
                break;
            }
        }
        if (defaultCwd.isEmpty() && !liveDirTargets.isEmpty()) {
            QuickDirTarget first = liveDirTargets.get(0);
            defaultCwd = first.path;
            defaultLabel = first.label;
        }
        selectedTargetMode = "new_tab";
        selectedTargetPaneId = 0L;
        selectedTargetCwd = defaultCwd;
        selectedTargetLabel = "+ Таб · " + defaultLabel;
    }

    private static String shortDirLabel(String cwd) {
        if (TextUtils.isEmpty(cwd)) {
            return "~";
        }
        String trimmed = cwd.endsWith("/") && cwd.length() > 1
                ? cwd.substring(0, cwd.length() - 1) : cwd;
        if ("~".equals(trimmed) || trimmed.matches("^/home/[^/]+$")) {
            return "~";
        }
        int slash = trimmed.lastIndexOf('/');
        return slash >= 0 && slash + 1 < trimmed.length()
                ? trimmed.substring(slash + 1) : trimmed;
    }

    private void refreshTargetChips() {
        if (targetChipsScroll == null || targetChipsRow == null) {
            return;
        }
        targetChipsRow.removeAllViews();
        boolean showTargets = (selectedMode != 0)
                || !pendingImagePaths.isEmpty()
                || !TextUtils.isEmpty(pendingSharedText);
        if (!showTargets || (livePaneTargets.isEmpty() && liveDirTargets.isEmpty())) {
            targetChipsScroll.setVisibility(View.GONE);
            return;
        }
        ensureBusySafeDefaultTarget();

        String baseCwd = !selectedTargetCwd.isEmpty()
                ? selectedTargetCwd
                : (!liveDirTargets.isEmpty() ? liveDirTargets.get(0).path : "");
        String baseDirLabel = shortDirLabel(baseCwd);

        boolean newTabSel = "new_tab".equals(selectedTargetMode) && baseCwd.equals(selectedTargetCwd);
        addTargetChip("+ Таб · " + baseDirLabel, newTabSel, false, () -> {
            userPickedTarget = true;
            selectedTargetMode = "new_tab";
            selectedTargetPaneId = 0L;
            selectedTargetCwd = baseCwd;
            selectedTargetLabel = "+ Таб · " + baseDirLabel;
            refreshTargetChips();
        });

        boolean splitSel = "split".equals(selectedTargetMode);
        addTargetChip("+ Сплит", splitSel, false, () -> {
            userPickedTarget = true;
            selectedTargetMode = "split";
            selectedTargetPaneId = 0L;
            selectedTargetCwd = baseCwd;
            selectedTargetLabel = "+ Сплит · " + baseDirLabel;
            refreshTargetChips();
        });

        for (DesktopPaneTarget p : livePaneTargets) {
            String dot = p.busy ? "● " : "○ ";
            String title = dot + (!p.label.isEmpty() ? p.label : shortDirLabel(p.cwd));
            if (p.splitCount > 1 && !title.contains("pane")) {
                title = title + " · " + p.splitCount;
            }
            boolean isSel = "pane".equals(selectedTargetMode) && selectedTargetPaneId == p.id;
            addTargetChip(title, isSel, p.busy, () -> {
                userPickedTarget = true;
                if (p.busy || !p.attaches) {
                    selectedTargetMode = "new_tab";
                    selectedTargetPaneId = 0L;
                    selectedTargetCwd = p.cwd;
                    selectedTargetLabel = "+ Таб · " + shortDirLabel(p.cwd);
                    Toast.makeText(
                            this,
                            "Вкладка занята — откроется новый таб в " + shortDirLabel(p.cwd),
                            Toast.LENGTH_SHORT).show();
                } else {
                    selectedTargetMode = "pane";
                    selectedTargetPaneId = p.id;
                    selectedTargetCwd = p.cwd;
                    selectedTargetLabel = p.label;
                }
                refreshTargetChips();
            });
        }

        for (QuickDirTarget d : liveDirTargets) {
            if (d.path.equals(baseCwd)) {
                continue;
            }
            boolean isSel = "new_tab".equals(selectedTargetMode) && d.path.equals(selectedTargetCwd);
            addTargetChip("+ " + d.label, isSel, false, () -> {
                userPickedTarget = true;
                selectedTargetMode = "new_tab";
                selectedTargetPaneId = 0L;
                selectedTargetCwd = d.path;
                selectedTargetLabel = "+ Таб · " + d.label;
                refreshTargetChips();
            });
        }

        targetChipsScroll.setVisibility(View.VISIBLE);
    }

    private void addTargetChip(String label, boolean selected, boolean busyDot, Runnable onClick) {
        TextView chip = new TextView(this);
        chip.setText(label);
        chip.setGravity(Gravity.CENTER);
        chip.setIncludeFontPadding(false);
        chip.setSingleLine(true);
        chip.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        chip.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        chip.setTextColor(selected ? COL_SEND_INK : (busyDot ? COL_TEXT_SECONDARY : COL_TEXT_PRIMARY));
        chip.setPadding(dp(11), dp(6), dp(11), dp(6));
        chip.setMinimumHeight(dp(32));

        GradientDrawable bg = new GradientDrawable();
        bg.setCornerRadius(dpf(16));
        if (selected) {
            bg.setColor(COL_ACCENT);
        } else {
            bg.setColor(COL_SUB_SURFACE);
            bg.setStroke(Math.max(1, dp(1)), busyDot ? COL_BUSY_BLUE_BORDER : COL_HAIRLINE_CARD);
        }
        chip.setBackground(bg);
        chip.setOnClickListener(v -> onClick.run());

        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        if (targetChipsRow.getChildCount() > 0) {
            lp.leftMargin = dp(6);
        }
        targetChipsRow.addView(chip, lp);
    }

    private void refreshOutboxStatusUi() {
        if (outboxStatusView == null) {
            return;
        }
        OutboxCryptoStore.PendingSummary sum = OutboxStore.pendingSummary(this);
        if (!sum.isEmpty()) {
            outboxStatusView.setText(sum.formatQueuedStatus());
            outboxStatusView.setTextColor(COL_ACCENT);
            outboxStatusView.setVisibility(View.VISIBLE);
        } else if (lastOutboxDelivered && !TextUtils.isEmpty(lastOutboxStatus)) {
            outboxStatusView.setText(lastOutboxStatus);
            outboxStatusView.setTextColor(COL_DONE_BLUE);
            outboxStatusView.setVisibility(View.VISIBLE);
        } else {
            outboxStatusView.setVisibility(View.GONE);
        }
    }

    private String selectedAgentId() {
        if (selectedMode > 0 && selectedMode < modeIds.length) {
            return modeIds[selectedMode];
        }
        return modeIds.length > 2 ? modeIds[2] : "";
    }

    private void triggerHandoffFromCard() {
        if (appLocked) {
            return;
        }
        String draft = promptInput != null ? promptInput.getText().toString().trim() : "";
        OverlayActionsHelper.HandoffPayload payload = OverlayActionsHelper.buildHandoffPayload(
                pendingSharedText, draft, lastReply, "");
        if (TextUtils.isEmpty(payload.text) && TextUtils.isEmpty(payload.url)
                && pendingImagePaths.isEmpty()) {
            Toast.makeText(this, "Добавь текст, ссылку или фото", Toast.LENGTH_SHORT).show();
            return;
        }
        ensureBusySafeDefaultTarget();
        String agent = selectedAgentId();
        String title = payload.title;
        if ((TextUtils.isEmpty(title) || "С телефона".equals(title)) && !pendingImagePaths.isEmpty()) {
            title = pendingImagePaths.size() == 1
                    ? "Фото с телефона"
                    : ("Фото с телефона (" + pendingImagePaths.size() + ")");
        }
        ArrayList<String> imgs = new ArrayList<>(pendingImagePaths);
        handoffToDesktopWithAttachments(
                this,
                "open_and_analyze",
                title,
                payload.text,
                payload.url,
                draft,
                selectedTargetMode,
                selectedTargetPaneId,
                selectedTargetCwd,
                agent,
                false,
                imgs,
                true);

        setPromptProgrammatically("");
        pendingSharedText = "";
        pendingImagePaths.clear();
        pendingIsScreenshot = false;
        refreshSharePreview();
        refreshTargetChips();
        refreshOutboxStatusUi();
        refreshComposerVisibility();
    }

    private void refreshStatusUi() {
        if (cardVisible && lastUnread) {
            lastUnread = false;
        }
        if (edgeHandle != null) {
            edgeHandle.setStatus(lastBusy, !cardVisible && lastUnread);
        }
        syncDotMode();
        if (dockMascot != null) {
            dockMascot.setStatus(lastBusy, !cardVisible && lastUnread);
            if (lastBusy) {
                dockMascot.setSleeping(false);
            }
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
            replyView.setText(showReply ? renderMarkdown(lastReply) : "");
            replyScroll.setVisibility(showReply ? View.VISIBLE : View.GONE);
            if (showReply) {
                replyScroll.post(() -> replyScroll.fullScroll(View.FOCUS_DOWN));
            }
        }
        refreshHeaderAndMenu();
        refreshActionChips();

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
            if (shareThumbsScroll != null) {
                shareThumbsScroll.setVisibility(View.GONE);
            }
            return;
        }
        if (hasImgs) {
            if (pendingImagePaths.size() == 1) {
                Bitmap thumb = decodeThumb(pendingImagePaths.get(0), dp(50));
                if (thumb != null) {
                    shareThumbView.setImageBitmap(thumb);
                    shareThumbView.setVisibility(View.VISIBLE);
                } else {
                    shareThumbView.setVisibility(View.GONE);
                }
                if (shareThumbsScroll != null) {
                    shareThumbsScroll.setVisibility(View.GONE);
                }
            } else {
                shareThumbView.setVisibility(View.GONE);
                if (shareThumbsRow != null && shareThumbsScroll != null) {
                    shareThumbsRow.removeAllViews();
                    int limit = Math.min(pendingImagePaths.size(), OutboxCryptoStore.MAX_ATTACHMENTS);
                    for (int i = 0; i < limit; i++) {
                        Bitmap bm = decodeThumb(pendingImagePaths.get(i), dp(52));
                        if (bm == null) {
                            continue;
                        }
                        ImageView iv = new ImageView(this);
                        iv.setScaleType(ImageView.ScaleType.CENTER_CROP);
                        iv.setClipToOutline(true);
                        GradientDrawable bg = new GradientDrawable();
                        bg.setCornerRadius(dpf(10));
                        bg.setColor(0xFF282C36);
                        iv.setBackground(bg);
                        iv.setImageBitmap(bm);
                        LinearLayout.LayoutParams ilp = new LinearLayout.LayoutParams(dp(52), dp(52));
                        if (i > 0) {
                            ilp.leftMargin = dp(6);
                        }
                        shareThumbsRow.addView(iv, ilp);
                    }
                    shareThumbsScroll.setVisibility(
                            shareThumbsRow.getChildCount() > 0 ? View.VISIBLE : View.GONE);
                }
            }
            if (pendingIsScreenshot && pendingImagePaths.size() == 1) {
                shareTitleView.setText("Снимок экрана");
                shareSubView.setText(hasText
                        ? pendingSharedText.replace('\n', ' ').trim()
                        : "Отправится с запросом");
            } else {
                shareTitleView.setText(pendingImagePaths.size() == 1
                        ? "1 фото · готово к отправке"
                        : (pendingImagePaths.size() + " фото · готовы к отправке"));
                shareSubView.setText(hasText
                        ? pendingSharedText.replace('\n', ' ').trim()
                        : "Все снимки сохранятся при отправке");
            }
        } else {
            shareThumbView.setVisibility(View.GONE);
            if (shareThumbsScroll != null) {
                shareThumbsScroll.setVisibility(View.GONE);
            }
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

    // ── Lightweight Native Markdown Renderer for Carly Overlay Replies ──────

    private static CharSequence renderMarkdown(String raw) {
        if (TextUtils.isEmpty(raw)) {
            return "";
        }
        SpannableStringBuilder out = new SpannableStringBuilder();
        String[] lines = raw.replace("\r\n", "\n").replace('\r', '\n').split("\n", -1);
        boolean inFence = false;
        for (int li = 0; li < lines.length; li++) {
            String line = lines[li];
            String trimmed = line.trim();
            if (trimmed.startsWith("```")) {
                inFence = !inFence;
                continue;
            }
            if (out.length() > 0) {
                out.append('\n');
            }
            if (inFence) {
                int start = out.length();
                out.append(line);
                out.setSpan(new TypefaceSpan("monospace"), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                out.setSpan(new RelativeSizeSpan(0.92f), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                out.setSpan(new BackgroundColorSpan(COL_MD_CODE_BG), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                continue;
            }
            // Headings (# .. ####)
            int hashCount = 0;
            while (hashCount < trimmed.length() && hashCount < 4 && trimmed.charAt(hashCount) == '#') {
                hashCount++;
            }
            if (hashCount > 0 && hashCount < trimmed.length() && trimmed.charAt(hashCount) == ' ') {
                int start = out.length();
                appendInlineMarkdown(out, trimmed.substring(hashCount + 1).trim());
                out.setSpan(new StyleSpan(Typeface.BOLD), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                out.setSpan(new RelativeSizeSpan(hashCount <= 2 ? 1.08f : 1.03f), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                continue;
            }
            // Blockquotes
            if (trimmed.startsWith("> ")) {
                int start = out.length();
                out.append("│ ");
                appendInlineMarkdown(out, trimmed.substring(2));
                out.setSpan(new ForegroundColorSpan(COL_TEXT_SECONDARY), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                continue;
            }
            // Unordered list bullets
            if ((trimmed.startsWith("- ") || trimmed.startsWith("* ")) && trimmed.length() > 2) {
                out.append("• ");
                appendInlineMarkdown(out, trimmed.substring(2));
                continue;
            }
            appendInlineMarkdown(out, line);
        }
        return out;
    }

    private static void appendInlineMarkdown(SpannableStringBuilder out, String text) {
        int n = text.length();
        int i = 0;
        while (i < n) {
            char c = text.charAt(i);
            // Inline code: `...`
            if (c == '`') {
                int end = text.indexOf('`', i + 1);
                if (end > i + 1) {
                    int start = out.length();
                    out.append(text, i + 1, end);
                    out.setSpan(new TypefaceSpan("monospace"), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                    out.setSpan(new RelativeSizeSpan(0.92f), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                    out.setSpan(new BackgroundColorSpan(COL_MD_CODE_BG), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                    i = end + 1;
                    continue;
                }
            }
            // Markdown link: [label](url)
            if (c == '[') {
                int closeBracket = text.indexOf(']', i + 1);
                if (closeBracket > i + 1 && closeBracket + 1 < n && text.charAt(closeBracket + 1) == '(') {
                    int closeParen = text.indexOf(')', closeBracket + 2);
                    if (closeParen > closeBracket + 2) {
                        int start = out.length();
                        appendInlineMarkdown(out, text.substring(i + 1, closeBracket));
                        out.setSpan(new ForegroundColorSpan(COL_MD_LINK), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                        out.setSpan(new UnderlineSpan(), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                        i = closeParen + 1;
                        continue;
                    }
                }
            }
            // Bold: **...** or __...__
            if ((c == '*' || c == '_') && i + 1 < n && text.charAt(i + 1) == c) {
                String delim = c == '*' ? "**" : "__";
                int end = text.indexOf(delim, i + 2);
                if (end > i + 2) {
                    int start = out.length();
                    appendInlineMarkdown(out, text.substring(i + 2, end));
                    out.setSpan(new StyleSpan(Typeface.BOLD), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                    i = end + 2;
                    continue;
                }
            }
            // Strikethrough: ~~...~~
            if (c == '~' && i + 1 < n && text.charAt(i + 1) == '~') {
                int end = text.indexOf("~~", i + 2);
                if (end > i + 2) {
                    int start = out.length();
                    appendInlineMarkdown(out, text.substring(i + 2, end));
                    out.setSpan(new StrikethroughSpan(), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                    i = end + 2;
                    continue;
                }
            }
            // Italic: *...* (avoid matching spaces right after opening '*')
            if (c == '*' && i + 1 < n && !Character.isWhitespace(text.charAt(i + 1))) {
                int end = text.indexOf('*', i + 1);
                if (end > i + 1 && !Character.isWhitespace(text.charAt(end - 1))) {
                    int start = out.length();
                    appendInlineMarkdown(out, text.substring(i + 1, end));
                    out.setSpan(new StyleSpan(Typeface.ITALIC), start, out.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
                    i = end + 1;
                    continue;
                }
            }
            out.append(c);
            i++;
        }
    }

    // ── Voice Capture Inside Capsule ─────────────────────────────────────────

    private void setCardKeepScreenOn(boolean keepOn) {
        if (cardDialog == null) {
            return;
        }
        Window w = cardDialog.getWindow();
        if (w == null) {
            return;
        }
        try {
            if (keepOn) {
                w.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            } else {
                w.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            }
        } catch (Exception ignored) {
        }
    }

    private void startVoiceCapture() {
        if (appLocked || voiceRecording) {
            return;
        }
        if (promptInput != null) {
            savedSelectionStart = Math.max(0, promptInput.getSelectionStart());
            savedSelectionEnd = Math.max(savedSelectionStart, promptInput.getSelectionEnd());
        }
        final long captureId = NEXT_VOICE_CAPTURE_ID.getAndIncrement();
        VoiceCaptureService.OverlayCallback cb = new VoiceCaptureService.OverlayCallback() {
            @Override
            public void onStarted(long id) {
                MAIN.post(() -> {
                    if (appLocked || id != activeVoiceCaptureId) {
                        VoiceCaptureService.cancelOverlayCapture(id);
                    }
                });
            }

            @Override
            public void onFinished(long id, byte[] pcm) {
                MAIN.post(() -> handleOverlayVoiceFinished(id, pcm));
            }

            @Override
            public void onCancelled(long id, String error) {
                MAIN.post(() -> {
                    if (id != activeVoiceCaptureId) {
                        return;
                    }
                    MAIN.removeCallbacks(voiceTick);
                    voiceRecording = false;
                    voicePaused = false;
                    activeVoiceCaptureId = 0L;
                    voiceUsingFgs = false;
                    setCardKeepScreenOn(false);
                    if (headerMascot != null) {
                        headerMascot.setListeningLevel(0f);
                        headerMascot.setSleeping(false);
                    }
                    refreshComposerVisibility();
                    if (!TextUtils.isEmpty(error) && statusLineView != null) {
                        statusLineView.setText(error);
                        statusLineView.setTextColor(COL_ERROR);
                        statusLineView.setVisibility(View.VISIBLE);
                    }
                });
            }
        };

        String res = VoiceCaptureService.startOverlayCapture(this, captureId, cb);
        boolean usingFgs = "starting".equals(res);
        if (!usingFgs) {
            // Fallback only if FGS launch failed (never bypasses exclusive owner lock).
            String direct = VoiceRecorder.startOwned(this, VoiceRecorder.OWNER_OVERLAY, captureId, null);
            if (!"ok".equals(direct)) {
                String msg = direct.startsWith("error:") ? direct.substring(6).trim() : direct;
                if (statusLineView != null) {
                    statusLineView.setText(msg.isEmpty() ? "Микрофон недоступен в фоне" : msg);
                    statusLineView.setTextColor(COL_ERROR);
                    statusLineView.setVisibility(View.VISIBLE);
                }
                return;
            }
        }
        activeVoiceCaptureId = captureId;
        voiceUsingFgs = usingFgs;
        voiceRecording = true;
        voicePaused = false;
        setCardKeepScreenOn(true);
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
            if (voiceUsingFgs) {
                VoiceCaptureService.resumeOverlayCapture(activeVoiceCaptureId);
            } else {
                VoiceRecorder.resumeOwned(VoiceRecorder.OWNER_OVERLAY, activeVoiceCaptureId);
            }
            voicePaused = false;
            setCardKeepScreenOn(true);
            voiceStartedAtMs = System.currentTimeMillis();
            if (voicePauseGlyph != null) {
                voicePauseGlyph.setKind(GlyphView.KIND_PAUSE);
            }
            if (headerMascot != null) {
                headerMascot.setSleeping(false);
            }
        } else {
            if (voiceUsingFgs) {
                VoiceCaptureService.pauseOverlayCapture(activeVoiceCaptureId);
            } else {
                VoiceRecorder.pauseOwned(VoiceRecorder.OWNER_OVERLAY, activeVoiceCaptureId);
            }
            voiceElapsedMs += Math.max(0L, System.currentTimeMillis() - voiceStartedAtMs);
            voicePaused = true;
            setCardKeepScreenOn(false);
            if (voicePauseGlyph != null) {
                voicePauseGlyph.setKind(GlyphView.KIND_PLAY);
            }
            if (headerMascot != null) {
                headerMascot.setListeningLevel(0f);
                headerMascot.setSleeping(true);
            }
        }
    }

    private void cancelVoiceCapture() {
        MAIN.removeCallbacks(voiceTick);
        long cid = activeVoiceCaptureId;
        boolean useFgs = voiceUsingFgs;
        voiceRecording = false;
        voicePaused = false;
        activeVoiceCaptureId = 0L;
        voiceUsingFgs = false;
        setCardKeepScreenOn(false);
        if (useFgs) {
            VoiceCaptureService.cancelOverlayCapture(cid);
        } else {
            VoiceRecorder.cancelOwned(VoiceRecorder.OWNER_OVERLAY, cid);
        }
        if (headerMascot != null) {
            headerMascot.setListeningLevel(0f);
            headerMascot.setSleeping(false);
        }
        refreshComposerVisibility();
    }

    private void finishVoiceCapture() {
        if (!voiceRecording) {
            return;
        }
        MAIN.removeCallbacks(voiceTick);
        long cid = activeVoiceCaptureId;
        boolean useFgs = voiceUsingFgs;
        voiceRecording = false;
        voicePaused = false;
        setCardKeepScreenOn(false);
        if (headerMascot != null) {
            headerMascot.setListeningLevel(0f);
            headerMascot.setSleeping(false);
        }
        if (useFgs) {
            voiceTranscribing = true;
            refreshComposerVisibility();
            VoiceCaptureService.finishOverlayCapture(cid);
            return;
        }
        activeVoiceCaptureId = 0L;
        voiceUsingFgs = false;
        byte[] pcm = VoiceRecorder.stopOwned(VoiceRecorder.OWNER_OVERLAY, cid);
        handleOverlayVoiceFinished(cid, pcm);
    }

    private void handleOverlayVoiceFinished(long captureId, byte[] pcm) {
        if (activeVoiceCaptureId == captureId) {
            activeVoiceCaptureId = 0L;
            voiceUsingFgs = false;
        }
        if (appLocked || pcm == null || pcm.length < 1600) {
            if (pcm != null) {
                Arrays.fill(pcm, (byte) 0);
            }
            voiceTranscribing = false;
            refreshComposerVisibility();
            return;
        }
        voiceTranscribing = true;
        refreshComposerVisibility();
        try {
            StencilActivity.deliverOverlayVoicePcm(pcm);
        } catch (Throwable t) {
            Log.w(TAG, "overlay voice JNI unavailable", t);
            Arrays.fill(pcm, (byte) 0);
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

        if (selectedMode != 0) {
            ensureBusySafeDefaultTarget();
            OverlayActionsHelper.HandoffPayload payload = OverlayActionsHelper.buildHandoffPayload(
                    sharedText, prompt, "", "");
            String agent = selectedAgentId();
            ArrayList<String> imgList = new ArrayList<>(pendingImagePaths);
            handoffToDesktopWithAttachments(
                    this,
                    "agent_spawn",
                    payload.title,
                    payload.text,
                    payload.url,
                    prompt,
                    selectedTargetMode,
                    selectedTargetPaneId,
                    selectedTargetCwd,
                    agent,
                    true,
                    imgList,
                    true);

            enhanceUndoAvailable = false;
            preEnhanceDraft = "";
            enhancing = false;
            activeEnhanceReqId = 0L;
            pendingSpotlight = null;
            lastSpotlight = null;
            if (spotlightController != null) {
                spotlightController.dismissImmediate();
            }
            setPromptProgrammatically("");
            pendingSharedText = "";
            pendingImagePaths.clear();
            pendingIsScreenshot = false;
            refreshSharePreview();
            refreshTargetChips();
            refreshOutboxStatusUi();
            refreshComposerVisibility();

            lastBusy = false;
            lastReply = "";
            lastStatus = !hostTransportConnected
                    ? (imgList.isEmpty()
                            ? "В очереди · ждёт связь"
                            : ("В очереди · " + imgList.size() + " фото сохранены"))
                    : ("Отправляю в " + modeLabels[selectedMode] + "…");
            refreshStatusUi();
            return;
        }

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

        enhanceUndoAvailable = false;
        preEnhanceDraft = "";
        enhancing = false;
        activeEnhanceReqId = 0L;
        pendingSpotlight = null;
        lastSpotlight = null;
        if (spotlightController != null) {
            spotlightController.dismissImmediate();
        }
        setPromptProgrammatically("");
        pendingSharedText = "";
        pendingImagePaths.clear();
        pendingIsScreenshot = false;
        refreshSharePreview();
        refreshTargetChips();
        refreshComposerVisibility();

        lastBusy = true;
        lastReply = "";
        lastStatus = "Думаю…";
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
            dotPaint.setColor(COL_DONE_BLUE);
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
                fillCol = 0xE64DA3FF;
            } else if (busy) {
                fillCol = 0xCC74B9FF;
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
     * Dark-glass floating capsule container for Carly {@code InlineFoldDock}:
     * {@code COL_PILL_BG} fill, subtle top specular sheen, and gradient hairline border.
     */
    private static final class DockCapsuleView extends FrameLayout {
        private final Paint fillPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint sheenPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint borderPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final RectF bounds = new RectF();
        private final RectF sheenBounds = new RectF();

        DockCapsuleView(Context context) {
            super(context);
            setWillNotDraw(false);
            fillPaint.setStyle(Paint.Style.FILL);
            fillPaint.setColor(COL_PILL_BG);
            sheenPaint.setStyle(Paint.Style.FILL);
            borderPaint.setStyle(Paint.Style.STROKE);
            if (Build.VERSION.SDK_INT >= 21) {
                float d = getResources().getDisplayMetrics().density;
                setElevation(10f * d);
            }
        }

        @Override
        protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
            DisplayMetrics dm = getResources().getDisplayMetrics();
            int maxW = Math.max(
                    Math.round(180f * dm.density),
                    dm.widthPixels - Math.round(20f * dm.density));
            int mode = MeasureSpec.getMode(widthMeasureSpec);
            int size = MeasureSpec.getSize(widthMeasureSpec);
            int clampedSpec;
            if (mode == MeasureSpec.UNSPECIFIED || size > maxW) {
                clampedSpec = MeasureSpec.makeMeasureSpec(maxW, MeasureSpec.AT_MOST);
            } else {
                clampedSpec = widthMeasureSpec;
            }
            super.onMeasure(clampedSpec, heightMeasureSpec);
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
            canvas.drawRoundRect(bounds, radius, radius, fillPaint);

            // Subtle top specular glass sheen
            sheenBounds.set(stroke, stroke, w - stroke, h * 0.52f);
            sheenPaint.setShader(new LinearGradient(
                    0f, stroke, 0f, h * 0.52f,
                    0x16FFFFFF, 0x00FFFFFF, Shader.TileMode.CLAMP));
            canvas.drawRoundRect(sheenBounds, radius, radius, sheenPaint);

            // Hairline specular border (brighter at top rim, softer at bottom)
            borderPaint.setStrokeWidth(stroke);
            borderPaint.setShader(new LinearGradient(
                    0f, 0f, 0f, h,
                    COL_DOCK_SPECULAR, 0x16FFFFFF, Shader.TileMode.CLAMP));
            canvas.drawRoundRect(bounds, radius, radius, borderPaint);
        }
    }

    /**
     * Compact icon button inside {@code InlineFoldDock} with subtle press pill
     * feedback and an optional tiny bottom-right corner disclosure triangle for
     * parent tools that expand inline sub-modes.
     */
    private static final class DockIconButton extends FrameLayout {
        private final boolean hasSubModes;
        private final Paint triPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint pressPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Path triPath = new Path();
        private final RectF pressRect = new RectF();
        private boolean pressedState = false;

        DockIconButton(Context context, int glyphKind, int color, boolean hasSubModes, boolean active) {
            super(context);
            this.hasSubModes = hasSubModes;
            setWillNotDraw(false);
            triPaint.setColor(0x88B9BFCC);
            triPaint.setStyle(Paint.Style.FILL);
            pressPaint.setColor(active ? COL_DOCK_ACTIVE_BG : 0x1FFFFFFF);
            pressPaint.setStyle(Paint.Style.FILL);

            int iconPx = Math.round(TypedValue.applyDimension(
                    TypedValue.COMPLEX_UNIT_DIP, 17f, getResources().getDisplayMetrics()));
            int boxPx = Math.round(TypedValue.applyDimension(
                    TypedValue.COMPLEX_UNIT_DIP, 22f, getResources().getDisplayMetrics()));
            GlyphView g = new GlyphView(context, glyphKind, active ? COL_SEND_INK : color, iconPx);
            addView(g, new LayoutParams(boxPx, boxPx, Gravity.CENTER));
        }

        @Override
        protected void drawableStateChanged() {
            super.drawableStateChanged();
            boolean nowPressed = isPressed();
            if (nowPressed != pressedState) {
                pressedState = nowPressed;
                invalidate();
            }
        }

        @Override
        protected void onDraw(Canvas canvas) {
            float w = getWidth();
            float h = getHeight();
            if (w <= 0 || h <= 0) {
                return;
            }
            float d = getResources().getDisplayMetrics().density;
            if (pressedState) {
                float inset = 2f * d;
                float r = 13f * d;
                pressRect.set(inset, inset, w - inset, h - inset);
                canvas.drawRoundRect(pressRect, r, r, pressPaint);
            }
            if (hasSubModes) {
                float sz = 4.2f * d;
                float rx = w - 4.5f * d;
                float by = h - 4.5f * d;
                triPath.reset();
                triPath.moveTo(rx, by - sz);
                triPath.lineTo(rx, by);
                triPath.lineTo(rx - sz, by);
                triPath.close();
                canvas.drawPath(triPath, triPaint);
            }
        }
    }

    /**
     * Expressive {@code LivingMascotMorph} cloud mascot shared by Carly and the
     * floating voice pill:
     * <ul>
     *   <li><b>Active / Listening / Busy:</b> crisp volumetric cloud silhouette,
     *       smooth eye-tracking toward recent touch/drag vector, attentive blink,
     *       and soft ember→violet→cyan reactive glow.</li>
     *   <li><b>Sleeping / Idle / Paused:</b> smooth silhouette morph toward a
     *       softened muted circular orb, horizontal sleepy dash eyes, and gentle
     *       drifting {@code Z z} particles whose {@code ValueAnimator} pauses
     *       cleanly when detached, hidden, or when reduced motion is active.</li>
     * </ul>
     */
    static final class MascotView extends View {
        private static final int MORPH_STEPS = 48;

        private final boolean showShadowAndBadge;
        private final Paint glowPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint shadowPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint bodyPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint rimPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint eyePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint zPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint badgePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint badgeRing = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Path basePath = new Path();
        private final Path morphPath = new Path();
        private final Path scaledPath = new Path();
        private final Matrix matrix = new Matrix();
        private final float[] awakePts = new float[MORPH_STEPS * 2];
        private final float[] sleepPts = new float[MORPH_STEPS * 2];

        private boolean busy;
        private boolean unread;
        private boolean sleeping;
        private float sleepProgress = 0f; // 0 = awake cloud, 1 = sleeping orb
        private float sleepZPhase = 0f;
        private float blinkClose = 0f; // 0 = open, 1 = closed
        private float lookDx = 0f;
        private float lookDy = 0f;
        private float targetLookDx = 0f;
        private float targetLookDy = 0f;
        private float listeningLevel = 0f;
        private float pulseScale = 1f;
        private ValueAnimator busyAnim;
        private ValueAnimator sleepMorphAnim;
        private ValueAnimator sleepZAnim;
        private ValueAnimator gazeAnim;
        private ValueAnimator blinkAnim;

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

            // Pre-sample awake cloud perimeter and angle-matched circular sleeping orb
            // so the morph smoothly relaxes cloud lobes without twisting.
            PathMeasure pm = new PathMeasure(basePath, true);
            float totalLen = pm.getLength();
            float[] pos = new float[2];
            float cx = 24f;
            float cy = 24f;
            float sleepR = 17.2f;
            for (int i = 0; i < MORPH_STEPS; i++) {
                float dist = (totalLen * i) / MORPH_STEPS;
                pm.getPosTan(dist, pos, null);
                awakePts[i * 2] = pos[0];
                awakePts[i * 2 + 1] = pos[1];
                double angle = Math.atan2(pos[1] - cy, pos[0] - cx);
                sleepPts[i * 2] = cx + (float) (Math.cos(angle) * sleepR);
                sleepPts[i * 2 + 1] = cy + (float) (Math.sin(angle) * sleepR);
            }

            glowPaint.setStyle(Paint.Style.FILL);
            shadowPaint.setColor(0x38000000);
            shadowPaint.setStyle(Paint.Style.FILL);
            bodyPaint.setStyle(Paint.Style.FILL);
            rimPaint.setColor(0x55FFFFFF);
            rimPaint.setStyle(Paint.Style.STROKE);
            eyePaint.setColor(0xFF181B25);
            eyePaint.setStyle(Paint.Style.FILL);

            zPaint.setColor(0xFFD0D6E4);
            zPaint.setStyle(Paint.Style.FILL);
            zPaint.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
            zPaint.setTextAlign(Paint.Align.CENTER);

            badgePaint.setColor(COL_ACCENT);
            badgePaint.setStyle(Paint.Style.FILL);
            badgeRing.setColor(0xFF181B22);
            badgeRing.setStyle(Paint.Style.STROKE);
        }

        boolean isSleeping() {
            return sleeping;
        }

        void setSleeping(boolean sleeping) {
            if (this.sleeping == sleeping) {
                if (sleeping && sleepZAnim == null && isAttachedToWindow() && getWindowVisibility() == VISIBLE) {
                    startSleepZAnim();
                }
                return;
            }
            this.sleeping = sleeping;
            if (sleeping) {
                stopBusyPulse();
                resetEyeLook();
            } else if (busy) {
                startBusyPulse();
            }

            if (sleepMorphAnim != null) {
                sleepMorphAnim.cancel();
                sleepMorphAnim = null;
            }
            float target = sleeping ? 1f : 0f;
            if (isReducedMotion(getContext())) {
                sleepProgress = target;
                stopSleepZAnim();
                invalidate();
                return;
            }

            sleepMorphAnim = ValueAnimator.ofFloat(sleepProgress, target);
            sleepMorphAnim.setDuration(sleeping ? 360L : 320L);
            sleepMorphAnim.setInterpolator(sleeping
                    ? new DecelerateInterpolator()
                    : new OvershootInterpolator(0.8f));
            sleepMorphAnim.addUpdateListener(anim -> {
                sleepProgress = (Float) anim.getAnimatedValue();
                invalidate();
            });
            sleepMorphAnim.start();

            if (sleeping) {
                startSleepZAnim();
            } else {
                stopSleepZAnim();
            }
        }

        void setStatus(boolean busy, boolean unread) {
            boolean wasBusy = this.busy;
            this.busy = busy;
            this.unread = unread;
            if (busy && sleeping) {
                setSleeping(false);
            }
            if (busy && !wasBusy && !sleeping) {
                startBusyPulse();
            } else if (!busy && wasBusy) {
                stopBusyPulse();
            }
            invalidate();
        }

        void setListeningLevel(float rms) {
            float clamped = Math.min(1f, Math.max(0f, rms));
            listeningLevel = listeningLevel * 0.58f + clamped * 0.42f;
            if (!sleeping) {
                float target = 1f + listeningLevel * 0.065f;
                pulseScale = pulseScale * 0.65f + target * 0.35f;
            }
            invalidate();
        }

        void setEyeLook(float vx, float vy) {
            float maxShift = 2.0f;
            float nx = Math.max(-maxShift, Math.min(maxShift, vx * 0.16f));
            float ny = Math.max(-maxShift, Math.min(maxShift, vy * 0.16f));
            animateGazeTo(nx, ny, 95L);
        }

        void resetEyeLook() {
            animateGazeTo(0f, 0f, 180L);
        }

        private void animateGazeTo(float nx, float ny, long durationMs) {
            targetLookDx = nx;
            targetLookDy = ny;
            if (gazeAnim != null) {
                gazeAnim.cancel();
                gazeAnim = null;
            }
            if (isReducedMotion(getContext())) {
                lookDx = nx;
                lookDy = ny;
                invalidate();
                return;
            }
            final float startDx = lookDx;
            final float startDy = lookDy;
            gazeAnim = ValueAnimator.ofFloat(0f, 1f);
            gazeAnim.setDuration(durationMs);
            gazeAnim.setInterpolator(new DecelerateInterpolator());
            gazeAnim.addUpdateListener(anim -> {
                float f = (Float) anim.getAnimatedValue();
                lookDx = startDx + (targetLookDx - startDx) * f;
                lookDy = startDy + (targetLookDy - startDy) * f;
                invalidate();
            });
            gazeAnim.start();
        }

        void triggerBlink() {
            if (sleeping || sleepProgress > 0.3f || isReducedMotion(getContext())) {
                return;
            }
            if (blinkAnim != null) {
                blinkAnim.cancel();
            }
            blinkAnim = ValueAnimator.ofFloat(0f, 1f, 1f, 0f);
            blinkAnim.setDuration(190L);
            blinkAnim.addUpdateListener(anim -> {
                blinkClose = (Float) anim.getAnimatedValue();
                invalidate();
            });
            blinkAnim.start();
        }

        void pauseAnimations() {
            stopBusyPulse();
            stopSleepZAnim();
            if (sleepMorphAnim != null) {
                sleepMorphAnim.cancel();
                sleepMorphAnim = null;
            }
            if (gazeAnim != null) {
                gazeAnim.cancel();
                gazeAnim = null;
            }
            if (blinkAnim != null) {
                blinkAnim.cancel();
                blinkAnim = null;
                blinkClose = 0f;
            }
        }

        private void startBusyPulse() {
            stopBusyPulse();
            if (isReducedMotion(getContext())) {
                pulseScale = 1f;
                return;
            }
            busyAnim = ValueAnimator.ofFloat(0.97f, 1.045f);
            busyAnim.setDuration(820L);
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

        private void startSleepZAnim() {
            stopSleepZAnim();
            if (!sleeping || isReducedMotion(getContext())) {
                sleepZPhase = 0.35f;
                invalidate();
                return;
            }
            if (!isAttachedToWindow() || getWindowVisibility() != VISIBLE) {
                return;
            }
            sleepZAnim = ValueAnimator.ofFloat(0f, 1f);
            sleepZAnim.setDuration(3000L);
            sleepZAnim.setInterpolator(new LinearInterpolator());
            sleepZAnim.setRepeatCount(ValueAnimator.INFINITE);
            sleepZAnim.addUpdateListener(anim -> {
                sleepZPhase = (Float) anim.getAnimatedValue();
                invalidate();
            });
            sleepZAnim.start();
        }

        private void stopSleepZAnim() {
            if (sleepZAnim != null) {
                sleepZAnim.cancel();
                sleepZAnim = null;
            }
        }

        @Override
        protected void onAttachedToWindow() {
            super.onAttachedToWindow();
            if (sleeping) {
                startSleepZAnim();
            } else if (busy) {
                startBusyPulse();
            }
        }

        @Override
        protected void onWindowVisibilityChanged(int visibility) {
            super.onWindowVisibilityChanged(visibility);
            if (visibility != VISIBLE) {
                pauseAnimations();
            } else if (sleeping) {
                startSleepZAnim();
            } else if (busy) {
                startBusyPulse();
            }
        }

        @Override
        protected void onDetachedFromWindow() {
            pauseAnimations();
            super.onDetachedFromWindow();
        }

        private static int blendColor(int from, int to, float t) {
            float c = Math.max(0f, Math.min(1f, t));
            int a = Math.round(Color.alpha(from) + (Color.alpha(to) - Color.alpha(from)) * c);
            int r = Math.round(Color.red(from) + (Color.red(to) - Color.red(from)) * c);
            int g = Math.round(Color.green(from) + (Color.green(to) - Color.green(from)) * c);
            int b = Math.round(Color.blue(from) + (Color.blue(to) - Color.blue(from)) * c);
            return Color.argb(a, r, g, b);
        }

        @Override
        protected void onDraw(Canvas canvas) {
            int w = getWidth();
            int h = getHeight();
            if (w <= 0 || h <= 0) {
                return;
            }
            float pad = showShadowAndBadge ? w * 0.13f : w * 0.06f;
            float avail = Math.min(w, h) - pad * 2f;
            float scale = avail / 48f;
            float ox = (w - avail) * 0.5f;
            float oy = (h - avail) * 0.5f;
            float sp = Math.max(0f, Math.min(1f, sleepProgress));

            canvas.save();
            float sleepShrink = 1f - sp * 0.07f;
            float effScale = pulseScale * sleepShrink;
            canvas.scale(effScale, effScale, w * 0.5f, h * 0.5f);

            // Reactive soft aurora glow when listening or busy (awake only)
            float glowStrength = (1f - sp) * Math.max(listeningLevel, busy ? 0.45f : 0f);
            if (glowStrength > 0.04f) {
                int centerCol = busy ? COL_AURORA_VIOLET : COL_AURORA_EMBER;
                int outerCol = busy ? COL_AURORA_CYAN : COL_AURORA_VIOLET;
                int alpha1 = Math.min(150, Math.round(glowStrength * 135f));
                int alpha2 = Math.min(70, Math.round(glowStrength * 64f));
                RadialGradient halo = new RadialGradient(
                        w * 0.5f,
                        h * 0.54f,
                        avail * (0.56f + glowStrength * 0.10f),
                        new int[] {
                            Color.argb(alpha1, Color.red(centerCol), Color.green(centerCol), Color.blue(centerCol)),
                            Color.argb(alpha2, Color.red(outerCol), Color.green(outerCol), Color.blue(outerCol)),
                            0x00000000
                        },
                        new float[] {0f, 0.58f, 1f},
                        Shader.TileMode.CLAMP);
                glowPaint.setShader(halo);
                canvas.drawCircle(w * 0.5f, h * 0.54f, avail * 0.62f, glowPaint);
            }

            // Build silhouette path (exact cloud when sp==0, smooth morphed orb when sp>0)
            matrix.reset();
            matrix.setScale(scale, scale);
            matrix.postTranslate(ox, oy);
            scaledPath.reset();
            if (sp <= 0.005f) {
                basePath.transform(matrix, scaledPath);
            } else {
                morphPath.reset();
                for (int i = 0; i < MORPH_STEPS; i++) {
                    float px = awakePts[i * 2] + (sleepPts[i * 2] - awakePts[i * 2]) * sp;
                    float py = awakePts[i * 2 + 1] + (sleepPts[i * 2 + 1] - awakePts[i * 2 + 1]) * sp;
                    if (i == 0) {
                        morphPath.moveTo(px, py);
                    } else {
                        morphPath.lineTo(px, py);
                    }
                }
                morphPath.close();
                morphPath.transform(matrix, scaledPath);
            }

            if (showShadowAndBadge) {
                shadowPaint.setShadowLayer(avail * 0.14f, 0f, avail * 0.07f, 0x44000000);
                canvas.drawPath(scaledPath, shadowPaint);
            }

            int c0 = blendColor(0xFFFFFFFF, 0xFFD2D7E2, sp);
            int c1 = blendColor(0xFFF0EFF8, 0xFFB0B8C9, sp);
            int c2 = blendColor(0xFFD9DCEC, 0xFF8C96AA, sp);
            int c3 = blendColor(0xFFB9C1D8, 0xFF6E778B, sp);
            RadialGradient grad = new RadialGradient(
                    ox + (15f + sp * 3f) * scale,
                    oy + (11f + sp * 3f) * scale,
                    39f * scale,
                    new int[] {c0, c1, c2, c3},
                    new float[] {0f, 0.42f, 0.80f, 1f},
                    Shader.TileMode.CLAMP);
            bodyPaint.setShader(grad);
            canvas.drawPath(scaledPath, bodyPaint);

            rimPaint.setColor(blendColor(0x55FFFFFF, 0x2EFFFFFF, sp));
            rimPaint.setStrokeWidth(Math.max(1f, scale * 0.55f));
            canvas.drawPath(scaledPath, rimPaint);

            // Expressive eyes: awake capsule pills (with gaze + blink) <-> sleepy horizontal dashes
            float awakeAttentiveX = busy ? 0.9f * scale : 0f;
            float awakeAttentiveY = busy ? -1.4f * scale : 0f;
            float exOff = (lookDx * scale + awakeAttentiveX) * (1f - sp);
            float eyOff = (lookDy * scale + awakeAttentiveY) * (1f - sp) + (sp * 2.2f * scale);

            float awakeRx = 1.9f * scale;
            float awakeRy = Math.max(0.55f * scale, 3.2f * scale * (1f - blinkClose * 0.86f));
            float sleepRx = 2.65f * scale;
            float sleepRy = 0.65f * scale;

            float rx = awakeRx + (sleepRx - awakeRx) * sp;
            float ry = awakeRy + (sleepRy - awakeRy) * sp;
            float eyeSpread = (4.0f + sp * 0.9f) * scale;
            float cy = oy + 21.5f * scale + eyOff;
            float cxMid = ox + 24f * scale + exOff;
            float lx = cxMid - eyeSpread;
            float rxPos = cxMid + eyeSpread;

            eyePaint.setColor(blendColor(0xFF181B25, 0xFF343B4A, sp));
            canvas.drawRoundRect(lx - rx, cy - ry, lx + rx, cy + ry, ry, ry, eyePaint);
            canvas.drawRoundRect(rxPos - rx, cy - ry, rxPos + rx, cy + ry, ry, ry, eyePaint);

            canvas.restore();

            // Drifting Z z sleep particles (drawn outside scale transform so they float above top-right)
            if (sp > 0.35f) {
                float zVis = Math.min(1f, (sp - 0.35f) / 0.65f);
                for (int i = 0; i < 3; i++) {
                    float p = (sleepZPhase + i * 0.333f) % 1f;
                    float alphaCurve = (p < 0.25f)
                            ? (p / 0.25f)
                            : (p > 0.72f ? (1f - p) / 0.28f : 1f);
                    int alpha = Math.max(0, Math.min(235, Math.round(alphaCurve * zVis * 220f)));
                    if (alpha <= 4) {
                        continue;
                    }
                    float zSize = (6.2f + p * 4.4f) * scale;
                    float zx = ox + (34.5f + p * 9.5f + (float) Math.sin(p * Math.PI * 2.0) * 1.4f) * scale;
                    float zy = oy + (15.5f - p * 14.5f) * scale;
                    zPaint.setTextSize(zSize);
                    zPaint.setAlpha(alpha);
                    canvas.drawText(i % 2 == 0 ? "Z" : "z", zx, zy, zPaint);
                }
            }

            if (showShadowAndBadge && (unread || busy)) {
                float br = avail * 0.115f;
                float bx = ox + 40f * scale;
                float by = oy + 9f * scale;
                badgePaint.setColor(unread ? COL_DONE_BLUE : 0xFF74B9FF);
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

    /** Crisp custom vector icons for Carly InlineFoldDock, card, and voice pill. */
    static final class GlyphView extends View {
        static final int KIND_CLOSE = 1;
        static final int KIND_MIC = 2;
        static final int KIND_SEND_UP = 3;
        static final int KIND_PAUSE = 4;
        static final int KIND_PLAY = 5;
        static final int KIND_CHECK = 6;
        static final int KIND_SCREEN = 7;
        static final int KIND_REWRITE = 8;
        static final int KIND_AGENT = 9;
        static final int KIND_PC = 10;
        static final int KIND_OCR = 11;
        static final int KIND_SUMMARY = 12;
        static final int KIND_TRANSLATE = 13;
        static final int KIND_TRIM = 14;
        static final int KIND_SPARKLE = 15;
        static final int KIND_UNDO = 16;
        static final int KIND_RECALL = 17;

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
                case KIND_REWRITE: {
                    // Stylus pen nib + sparkle dot
                    Path pen = new Path();
                    pen.moveTo(cx - r * 0.78f, cy + r * 0.78f);
                    pen.lineTo(cx - r * 0.56f, cy + r * 0.14f);
                    pen.lineTo(cx + r * 0.34f, cy - r * 0.76f);
                    pen.lineTo(cx + r * 0.76f, cy - r * 0.34f);
                    pen.lineTo(cx - r * 0.14f, cy + r * 0.56f);
                    pen.close();
                    canvas.drawPath(pen, stroke);
                    canvas.drawCircle(cx - r * 0.62f, cy - r * 0.62f, r * 0.16f, fill);
                    break;
                }
                case KIND_AGENT: {
                    // 4-point AI spark star
                    Path star = new Path();
                    star.moveTo(cx, cy - r * 0.92f);
                    star.quadTo(cx + r * 0.12f, cy - r * 0.12f, cx + r * 0.92f, cy);
                    star.quadTo(cx + r * 0.12f, cy + r * 0.12f, cx, cy + r * 0.92f);
                    star.quadTo(cx - r * 0.12f, cy + r * 0.12f, cx - r * 0.92f, cy);
                    star.quadTo(cx - r * 0.12f, cy - r * 0.12f, cx, cy - r * 0.92f);
                    star.close();
                    canvas.drawPath(star, stroke);
                    break;
                }
                case KIND_PC: {
                    // Minimal monitor frame + stand
                    RectF monitor = new RectF(cx - r * 0.90f, cy - r * 0.68f, cx + r * 0.90f, cy + r * 0.36f);
                    canvas.drawRoundRect(monitor, r * 0.20f, r * 0.20f, stroke);
                    canvas.drawLine(cx, cy + r * 0.36f, cx, cy + r * 0.76f, stroke);
                    canvas.drawLine(cx - r * 0.46f, cy + r * 0.76f, cx + r * 0.46f, cy + r * 0.76f, stroke);
                    break;
                }
                case KIND_OCR: {
                    // Text lines for OCR extract
                    canvas.drawLine(cx - r * 0.72f, cy - r * 0.48f, cx + r * 0.72f, cy - r * 0.48f, stroke);
                    canvas.drawLine(cx - r * 0.72f, cy, cx + r * 0.72f, cy, stroke);
                    canvas.drawLine(cx - r * 0.72f, cy + r * 0.48f, cx + r * 0.28f, cy + r * 0.48f, stroke);
                    break;
                }
                case KIND_SUMMARY: {
                    // Bullet points summary
                    canvas.drawCircle(cx - r * 0.68f, cy - r * 0.42f, r * 0.14f, fill);
                    canvas.drawLine(cx - r * 0.26f, cy - r * 0.42f, cx + r * 0.76f, cy - r * 0.42f, stroke);
                    canvas.drawCircle(cx - r * 0.68f, cy + r * 0.36f, r * 0.14f, fill);
                    canvas.drawLine(cx - r * 0.26f, cy + r * 0.36f, cx + r * 0.56f, cy + r * 0.36f, stroke);
                    break;
                }
                case KIND_TRANSLATE: {
                    // Minimal globe meridians for translate
                    canvas.drawCircle(cx, cy, r * 0.80f, stroke);
                    canvas.drawLine(cx - r * 0.78f, cy, cx + r * 0.78f, cy, stroke);
                    RectF oval = new RectF(cx - r * 0.38f, cy - r * 0.80f, cx + r * 0.38f, cy + r * 0.80f);
                    canvas.drawOval(oval, stroke);
                    break;
                }
                case KIND_TRIM: {
                    // Compress inward arrows for concise rewrite
                    canvas.drawLine(cx - r * 0.80f, cy, cx - r * 0.18f, cy, stroke);
                    canvas.drawLine(cx + r * 0.80f, cy, cx + r * 0.18f, cy, stroke);
                    canvas.drawLine(cx - r * 0.40f, cy - r * 0.34f, cx - r * 0.16f, cy, stroke);
                    canvas.drawLine(cx - r * 0.40f, cy + r * 0.34f, cx - r * 0.16f, cy, stroke);
                    canvas.drawLine(cx + r * 0.40f, cy - r * 0.34f, cx + r * 0.16f, cy, stroke);
                    canvas.drawLine(cx + r * 0.40f, cy + r * 0.34f, cx + r * 0.16f, cy, stroke);
                    break;
                }
                case KIND_SPARKLE: {
                    // Calm 4-point sparkle + micro dot for inline prompt enhance
                    Path sp = new Path();
                    sp.moveTo(cx - r * 0.08f, cy - r * 0.86f);
                    sp.quadTo(cx + r * 0.04f, cy - r * 0.10f, cx + r * 0.78f, cy - r * 0.02f);
                    sp.quadTo(cx + r * 0.04f, cy + r * 0.08f, cx - r * 0.08f, cy + r * 0.84f);
                    sp.quadTo(cx - r * 0.18f, cy + r * 0.08f, cx - r * 0.86f, cy - r * 0.02f);
                    sp.quadTo(cx - r * 0.18f, cy - r * 0.10f, cx - r * 0.08f, cy - r * 0.86f);
                    sp.close();
                    canvas.drawPath(sp, stroke);
                    canvas.drawCircle(cx + r * 0.62f, cy - r * 0.62f, r * 0.15f, fill);
                    break;
                }
                case KIND_UNDO: {
                    // Crisp curved undo arrow
                    Path u = new Path();
                    u.moveTo(cx - r * 0.68f, cy - r * 0.22f);
                    u.lineTo(cx + r * 0.14f, cy - r * 0.22f);
                    u.cubicTo(cx + r * 0.78f, cy - r * 0.22f, cx + r * 0.78f, cy + r * 0.62f, cx + r * 0.10f, cy + r * 0.62f);
                    u.lineTo(cx - r * 0.32f, cy + r * 0.62f);
                    canvas.drawPath(u, stroke);
                    Path tip = new Path();
                    tip.moveTo(cx - r * 0.36f, cy - r * 0.56f);
                    tip.lineTo(cx - r * 0.72f, cy - r * 0.22f);
                    tip.lineTo(cx - r * 0.36f, cy + r * 0.12f);
                    canvas.drawPath(tip, stroke);
                    break;
                }
                case KIND_RECALL: {
                    // Calm 60s rewind arc + center ember dot ("Мелькнуло")
                    RectF arc = new RectF(cx - r * 0.76f, cy - r * 0.76f, cx + r * 0.76f, cy + r * 0.76f);
                    canvas.drawArc(arc, -155f, 290f, false, stroke);
                    Path tip = new Path();
                    tip.moveTo(cx - r * 0.86f, cy - r * 0.12f);
                    tip.lineTo(cx - r * 0.68f, cy - r * 0.56f);
                    tip.lineTo(cx - r * 0.28f, cy - r * 0.34f);
                    canvas.drawPath(tip, stroke);
                    canvas.drawCircle(cx, cy, r * 0.20f, fill);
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
