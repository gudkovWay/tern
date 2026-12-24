package so.stencil.platform;

import android.app.Dialog;
import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.RadialGradient;
import android.graphics.Shader;
import android.graphics.Typeface;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.text.TextUtils;
import android.util.DisplayMetrics;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.util.ArrayList;
import java.util.List;
import org.json.JSONArray;
import org.json.JSONObject;

/**
 * Calm dark-ember glass {@code "Мелькнуло"} instant recall card over other apps.
 *
 * Design & security invariants:
 * - Zero idle background polling: fetches {@code GET /v1/ring/recent} strictly
 *   on explicit user demand when opened.
 * - Uses API 31+ {@code Window.setBackgroundBlurRadius(80)} + {@code 0xDE181B22}
 *   ONLY when cross-window blur is supported and enabled, with strict fail-closed
 *   opaque {@code #FF1C1F27} fallback otherwise and {@code DecorView} padding forced to 0.
 * - Tactile finger-scrubbable dot-track, clean snippet card, single Ember CTA
 *   {@code "Отправить на комп"}, and zero dev-telemetry badges.
 * - Unconditionally wipes recalled entries from RAM and dismisses on
 *   {@code ACTION_SCREEN_OFF}, biometric lock, or service teardown.
 */
final class OverlayRecallCard {
    private static final String TAG = "stencil";
    private static final int RIBBON_SLOTS = 15;
    private static final int COL_TRACK_BG = 0xCC0E1117;
    private static final int COL_TRACK_BORDER = 0x1EFFFFFF;
    private static final int COL_SNIPPET_BG = 0x12FFFFFF;
    private static final int COL_SNIPPET_BORDER = 0x1AFFFFFF;
    private static final int COL_TEXT_PRIMARY = 0xFFF5F6FA;
    private static final int COL_TEXT_SECONDARY = 0xFFB9BFCC;
    private static final int COL_EMBER = 0xFFFF8F71;
    private static final int COL_DOT_CORAL = 0xFFFF6B6B;
    private static final int COL_SUB_SURFACE = 0x12FFFFFF;

    interface Callback {
        void onSendToDesktop(RecallItem item);
        void onDismissed();
    }

    static final class RecallItem {
        final String id;
        final String slot;
        final String title;
        final String text;
        final long ageSec;
        final boolean vanished;

        RecallItem(String id, String slot, String title, String text, long ageSec, boolean vanished) {
            this.id = id;
            this.slot = slot;
            this.title = title;
            this.text = text;
            this.ageSec = ageSec;
            this.vanished = vanished;
        }
    }

    private final Context context;
    private final WindowManager wm;
    private final Callback callback;

    private Dialog dialog;
    private FloatingAssistantService.MascotView mascotView;
    private TextView ageView;
    private RecallDotTrackView dotTrackView;
    private LinearLayout snippetBox;
    private View snippetDot;
    private TextView snippetTitleView;
    private TextView snippetBodyView;
    private TextView emptyView;
    private TextView sendBtn;

    private final ArrayList<RecallItem> entries = new ArrayList<>();
    private int selectedIndex = 0;
    private long activeReqId = 0L;
    private boolean loading = false;
    private String errorText = "";

    OverlayRecallCard(Context context, WindowManager wm, Callback callback) {
        this.context = context;
        this.wm = wm;
        this.callback = callback;
    }

    boolean isShowing() {
        return dialog != null && dialog.isShowing();
    }

    /** Opens the recall card in loading state for {@code reqId}. */
    void showLoading(long reqId) {
        if (wm == null || FloatingAssistantService.isLocked()
                || !FloatingAssistantService.canDrawOverlays(context)) {
            return;
        }
        activeReqId = reqId;
        loading = true;
        errorText = "";
        entries.clear();
        selectedIndex = 0;

        if (dialog == null || !dialog.isShowing()) {
            mountDialog();
        }
        renderState();
    }

    /** Applies entries fetched from {@code GET /v1/ring/recent} if {@code reqId} matches. */
    void deliverEntries(long reqId, String entriesJson, String error) {
        if (FloatingAssistantService.isLocked() || !isShowing() || reqId != activeReqId) {
            return;
        }
        loading = false;
        entries.clear();
        selectedIndex = 0;
        errorText = error != null ? error.trim() : "";

        if (errorText.isEmpty() && !TextUtils.isEmpty(entriesJson)) {
            try {
                JSONArray arr = new JSONArray(entriesJson);
                for (int i = 0; i < arr.length() && i < RIBBON_SLOTS; i++) {
                    JSONObject obj = arr.optJSONObject(i);
                    if (obj == null) {
                        continue;
                    }
                    String id = obj.optString("id", "");
                    String slot = obj.optString("slot", "");
                    String title = obj.optString("title", "").trim();
                    String text = obj.optString("text", "").trim();
                    long ageSec = Math.max(0L, obj.optLong("ageSec", 0L));
                    boolean vanished = obj.optBoolean("vanished", false);
                    if (!title.isEmpty() || !text.isEmpty()) {
                        entries.add(new RecallItem(id, slot, title, text, ageSec, vanished));
                    }
                }
            } catch (Throwable t) {
                Log.w(TAG, "failed to parse recall JSON", t);
                errorText = "Не удалось прочитать память";
            }
        }
        renderState();
    }

    /** Unconditionally wipes recalled entries from RAM and closes the dialog. */
    void clearAndDismissImmediate() {
        activeReqId = 0L;
        loading = false;
        errorText = "";
        entries.clear();
        selectedIndex = 0;
        if (mascotView != null) {
            mascotView.pauseAnimations();
        }
        if (dialog != null) {
            try {
                if (dialog.isShowing()) {
                    dialog.dismiss();
                }
            } catch (Exception ignored) {
            }
            dialog = null;
        }
        mascotView = null;
        ageView = null;
        dotTrackView = null;
        snippetBox = null;
        snippetDot = null;
        snippetTitleView = null;
        snippetBodyView = null;
        emptyView = null;
        sendBtn = null;
    }

    private void dismissByUser() {
        clearAndDismissImmediate();
        if (callback != null) {
            callback.onDismissed();
        }
    }

    private void mountDialog() {
        LinearLayout root = buildContentView();

        Dialog dlg = new Dialog(context, android.R.style.Theme_Translucent_NoTitleBar) {
            @Override
            public boolean dispatchKeyEvent(KeyEvent event) {
                if (event.getKeyCode() == KeyEvent.KEYCODE_BACK
                        && event.getAction() == KeyEvent.ACTION_UP) {
                    dismissByUser();
                    return true;
                }
                return super.dispatchKeyEvent(event);
            }
        };
        dlg.requestWindowFeature(Window.FEATURE_NO_TITLE);
        dlg.setCanceledOnTouchOutside(true);
        dlg.setOnCancelListener(d -> dismissByUser());
        dlg.setContentView(root);

        Window w = dlg.getWindow();
        if (w != null) {
            DisplayMetrics dm = context.getResources().getDisplayMetrics();
            int cardWidth = Math.min(dm.widthPixels - dp(24), dp(400));
            OverlayActionsHelper.applyCardWindowSurface(context, w, wm, 28f);
            w.addFlags(WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                    | WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH);

            WindowManager.LayoutParams lp = w.getAttributes();
            lp.type = Build.VERSION.SDK_INT >= 26
                    ? WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
                    : WindowManager.LayoutParams.TYPE_PHONE;
            lp.width = cardWidth;
            lp.height = WindowManager.LayoutParams.WRAP_CONTENT;
            lp.gravity = Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL;
            lp.y = dp(18);
            if (Build.VERSION.SDK_INT >= 30) {
                w.setDecorFitsSystemWindows(false);
            }
            w.setAttributes(lp);

            View decor = w.getDecorView();
            if (decor != null) {
                decor.setPadding(0, 0, 0, 0);
                decor.setOnApplyWindowInsetsListener((v, insets) -> {
                    v.setPadding(0, 0, 0, 0);
                    if (Build.VERSION.SDK_INT >= 30) {
                        return WindowInsets.CONSUMED;
                    }
                    return insets.consumeSystemWindowInsets();
                });
            }
        }

        try {
            dlg.show();
            dialog = dlg;
        } catch (Exception e) {
            Log.w(TAG, "failed to show recall dialog", e);
            clearAndDismissImmediate();
        }
    }

    private LinearLayout buildContentView() {
        LinearLayout root = new LinearLayout(context);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(dp(16), dp(14), dp(16), dp(16));
        root.setBackground(new ColorDrawable(Color.TRANSPARENT));

        // 1. Calm Header: mascot + "Мелькнуло" on left, relative age + close on right
        LinearLayout head = new LinearLayout(context);
        head.setOrientation(LinearLayout.HORIZONTAL);
        head.setGravity(Gravity.CENTER_VERTICAL);

        mascotView = new FloatingAssistantService.MascotView(context, false);
        LinearLayout.LayoutParams mLp = new LinearLayout.LayoutParams(dp(28), dp(28));
        mLp.rightMargin = dp(8);
        head.addView(mascotView, mLp);

        TextView titleView = new TextView(context);
        titleView.setText("Мелькнуло");
        titleView.setTextColor(COL_TEXT_PRIMARY);
        titleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15.5f);
        titleView.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        titleView.setIncludeFontPadding(false);
        head.addView(titleView, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));

        ageView = new TextView(context);
        ageView.setTextColor(COL_EMBER);
        ageView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f);
        ageView.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        ageView.setFontFeatureSettings("tnum");
        ageView.setIncludeFontPadding(false);
        LinearLayout.LayoutParams ageLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        ageLp.rightMargin = dp(6);
        head.addView(ageView, ageLp);

        FrameLayout closeHit = new FrameLayout(context);
        FrameLayout closeCircle = new FrameLayout(context);
        GradientDrawable closeBg = new GradientDrawable();
        closeBg.setShape(GradientDrawable.OVAL);
        closeBg.setColor(COL_SUB_SURFACE);
        closeCircle.setBackground(closeBg);
        FloatingAssistantService.GlyphView xGlyph = new FloatingAssistantService.GlyphView(
                context, FloatingAssistantService.GlyphView.KIND_CLOSE, COL_TEXT_SECONDARY, dp(11));
        closeCircle.addView(xGlyph, new FrameLayout.LayoutParams(dp(13), dp(13), Gravity.CENTER));
        closeHit.addView(closeCircle, new FrameLayout.LayoutParams(dp(26), dp(26), Gravity.CENTER));
        closeHit.setOnClickListener(v -> dismissByUser());
        head.addView(closeHit, new LinearLayout.LayoutParams(dp(36), dp(36)));

        root.addView(head, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        // 2. Tactile finger-scrubbable dot-track capsule
        dotTrackView = new RecallDotTrackView(context, idx -> {
            if (idx >= 0 && idx < entries.size() && idx != selectedIndex) {
                selectedIndex = idx;
                renderSelectedSnippet();
            }
        });
        LinearLayout.LayoutParams trackLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(40));
        trackLp.topMargin = dp(10);
        trackLp.bottomMargin = dp(10);
        root.addView(dotTrackView, trackLp);

        // 3. Snippet preview box
        snippetBox = new LinearLayout(context);
        snippetBox.setOrientation(LinearLayout.VERTICAL);
        snippetBox.setPadding(dp(14), dp(12), dp(14), dp(12));
        GradientDrawable snipBg = new GradientDrawable();
        snipBg.setCornerRadius(dpf(16));
        snipBg.setColor(COL_SNIPPET_BG);
        snipBg.setStroke(Math.max(1, dp(1)), COL_SNIPPET_BORDER);
        snippetBox.setBackground(snipBg);

        LinearLayout snipHead = new LinearLayout(context);
        snipHead.setOrientation(LinearLayout.HORIZONTAL);
        snipHead.setGravity(Gravity.CENTER_VERTICAL);

        snippetDot = new View(context);
        GradientDrawable sdBg = new GradientDrawable();
        sdBg.setShape(GradientDrawable.OVAL);
        sdBg.setColor(COL_DOT_CORAL);
        snippetDot.setBackground(sdBg);
        LinearLayout.LayoutParams sdLp = new LinearLayout.LayoutParams(dp(7), dp(7));
        sdLp.rightMargin = dp(8);
        snipHead.addView(snippetDot, sdLp);

        snippetTitleView = new TextView(context);
        snippetTitleView.setTextColor(COL_TEXT_PRIMARY);
        snippetTitleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14.5f);
        snippetTitleView.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        snippetTitleView.setMaxLines(2);
        snippetTitleView.setEllipsize(TextUtils.TruncateAt.END);
        snippetTitleView.setIncludeFontPadding(false);
        snipHead.addView(snippetTitleView, new LinearLayout.LayoutParams(
                0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        snippetBox.addView(snipHead);

        snippetBodyView = new TextView(context);
        snippetBodyView.setTextColor(COL_TEXT_SECONDARY);
        snippetBodyView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13.5f);
        snippetBodyView.setLineSpacing(dpf(2), 1f);
        snippetBodyView.setMaxLines(4);
        snippetBodyView.setEllipsize(TextUtils.TruncateAt.END);
        snippetBodyView.setIncludeFontPadding(false);
        LinearLayout.LayoutParams bodyLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        bodyLp.topMargin = dp(6);
        snippetBox.addView(snippetBodyView, bodyLp);

        LinearLayout.LayoutParams snipLp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        snipLp.bottomMargin = dp(12);
        root.addView(snippetBox, snipLp);

        // 4. Empty / loading / error message
        emptyView = new TextView(context);
        emptyView.setTextColor(COL_TEXT_SECONDARY);
        emptyView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f);
        emptyView.setGravity(Gravity.CENTER);
        emptyView.setPadding(dp(8), dp(14), dp(8), dp(14));
        emptyView.setVisibility(View.GONE);
        root.addView(emptyView, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        // 5. Single Ember CTA: "Отправить на комп"
        sendBtn = OverlayActionsHelper.makeFullWidthEmberCta(context, "Отправить на комп", () -> {
            if (selectedIndex >= 0 && selectedIndex < entries.size()) {
                RecallItem chosen = entries.get(selectedIndex);
                clearAndDismissImmediate();
                if (callback != null) {
                    callback.onSendToDesktop(chosen);
                }
            }
        });
        root.addView(sendBtn);

        return root;
    }

    private void renderState() {
        if (emptyView == null || snippetBox == null || dotTrackView == null || sendBtn == null) {
            return;
        }
        if (mascotView != null) {
            mascotView.setStatus(loading, false);
        }
        if (loading) {
            ageView.setText("");
            dotTrackView.setData(0, 0);
            dotTrackView.setVisibility(View.GONE);
            snippetBox.setVisibility(View.GONE);
            sendBtn.setVisibility(View.GONE);
            emptyView.setText("Проверяю последнюю минуту…");
            emptyView.setVisibility(View.VISIBLE);
            return;
        }
        if (!errorText.isEmpty()) {
            ageView.setText("");
            dotTrackView.setData(0, 0);
            dotTrackView.setVisibility(View.GONE);
            snippetBox.setVisibility(View.GONE);
            sendBtn.setVisibility(View.GONE);
            emptyView.setText(errorText);
            emptyView.setVisibility(View.VISIBLE);
            return;
        }
        if (entries.isEmpty()) {
            ageView.setText("");
            dotTrackView.setData(0, 0);
            dotTrackView.setVisibility(View.GONE);
            snippetBox.setVisibility(View.GONE);
            sendBtn.setVisibility(View.GONE);
            emptyView.setText("За последнюю минуту ничего не мелькнуло");
            emptyView.setVisibility(View.VISIBLE);
            return;
        }

        emptyView.setVisibility(View.GONE);
        dotTrackView.setVisibility(View.VISIBLE);
        snippetBox.setVisibility(View.VISIBLE);
        sendBtn.setVisibility(View.VISIBLE);
        if (selectedIndex >= entries.size()) {
            selectedIndex = 0;
        }
        renderSelectedSnippet();
    }

    private void renderSelectedSnippet() {
        if (entries.isEmpty() || selectedIndex < 0 || selectedIndex >= entries.size()) {
            return;
        }
        RecallItem item = entries.get(selectedIndex);
        if (ageView != null) {
            ageView.setText(OverlayActionsHelper.formatAgeRu(item.ageSec));
        }
        if (dotTrackView != null) {
            dotTrackView.setData(entries.size(), selectedIndex);
        }
        if (snippetTitleView != null) {
            snippetTitleView.setText(TextUtils.isEmpty(item.title) ? "Мелькнуло" : item.title);
        }
        if (snippetBodyView != null) {
            if (TextUtils.isEmpty(item.text)) {
                snippetBodyView.setVisibility(View.GONE);
            } else {
                snippetBodyView.setText(item.text);
                snippetBodyView.setVisibility(View.VISIBLE);
            }
        }
    }

    private int dp(float value) {
        return OverlayActionsHelper.dp(context, value);
    }

    private float dpf(float value) {
        return OverlayActionsHelper.dpf(context, value);
    }

    /**
     * Tactile finger-scrubbable dot-track matching the dark-ember recall ribbon:
     * newest entry sits toward center-right, older entries scrub leftward with
     * subtle haptic tick feedback on index changes.
     */
    private static final class RecallDotTrackView extends View {
        interface OnSelectListener {
            void onSelect(int entryIndex);
        }

        private final OnSelectListener listener;
        private final Paint bgPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint borderPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint dotPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint glowPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint activeRingPaint = new Paint(Paint.ANTI_ALIAS_FLAG);

        private int itemCount = 0;
        private int selectedEntry = 0;

        RecallDotTrackView(Context context, OnSelectListener listener) {
            super(context);
            this.listener = listener;
            bgPaint.setStyle(Paint.Style.FILL);
            bgPaint.setColor(COL_TRACK_BG);
            borderPaint.setStyle(Paint.Style.STROKE);
            borderPaint.setColor(COL_TRACK_BORDER);
            dotPaint.setStyle(Paint.Style.FILL);
            glowPaint.setStyle(Paint.Style.FILL);
            activeRingPaint.setStyle(Paint.Style.STROKE);
            activeRingPaint.setColor(0xAAFF8F71);
        }

        void setData(int count, int selected) {
            this.itemCount = Math.max(0, Math.min(RIBBON_SLOTS, count));
            this.selectedEntry = Math.max(0, Math.min(Math.max(0, this.itemCount - 1), selected));
            invalidate();
        }

        private int entryForSlot(int slot) {
            if (itemCount <= 0) {
                return -1;
            }
            int startPad = (RIBBON_SLOTS - itemCount) / 2;
            int offset = slot - startPad;
            if (offset < 0 || offset >= itemCount) {
                return -1;
            }
            // Rightmost occupied slot = newest (index 0), older to the left.
            return itemCount - 1 - offset;
        }

        @Override
        public boolean onTouchEvent(MotionEvent event) {
            if (itemCount <= 0) {
                return false;
            }
            int action = event.getActionMasked();
            if (action == MotionEvent.ACTION_DOWN || action == MotionEvent.ACTION_MOVE) {
                float w = Math.max(1f, getWidth());
                float padX = 16f * getResources().getDisplayMetrics().density;
                float usable = Math.max(1f, w - padX * 2f);
                float ratio = Math.max(0f, Math.min(1f, (event.getX() - padX) / usable));
                int slot = Math.round(ratio * (RIBBON_SLOTS - 1));
                int startPad = (RIBBON_SLOTS - itemCount) / 2;
                int clampedOffset = Math.max(0, Math.min(itemCount - 1, slot - startPad));
                int nextEntry = itemCount - 1 - clampedOffset;
                if (nextEntry != selectedEntry) {
                    selectedEntry = nextEntry;
                    performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK);
                    invalidate();
                    if (listener != null) {
                        listener.onSelect(nextEntry);
                    }
                }
                return true;
            }
            return action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL;
        }

        @Override
        protected void onDraw(Canvas canvas) {
            float w = getWidth();
            float h = getHeight();
            if (w <= 0 || h <= 0) {
                return;
            }
            float d = getResources().getDisplayMetrics().density;
            float stroke = Math.max(1f, d);
            float half = stroke * 0.5f;
            float r = 16f * d;

            canvas.drawRoundRect(half, half, w - half, h - half, r, r, bgPaint);
            borderPaint.setStrokeWidth(stroke);
            canvas.drawRoundRect(half, half, w - half, h - half, r, r, borderPaint);

            float padX = 18f * d;
            float usable = Math.max(1f, w - padX * 2f);
            float cy = h * 0.5f;
            float step = usable / Math.max(1, RIBBON_SLOTS - 1);

            for (int i = 0; i < RIBBON_SLOTS; i++) {
                float cx = padX + i * step;
                int entryIdx = entryForSlot(i);
                boolean isActive = entryIdx >= 0 && entryIdx == selectedEntry;
                if (isActive) {
                    float glowR = 13f * d;
                    glowPaint.setShader(new RadialGradient(
                            cx, cy, glowR,
                            new int[] {0x70FF8F71, 0x22FF8F71, 0x00FF8F71},
                            new float[] {0f, 0.55f, 1f},
                            Shader.TileMode.CLAMP));
                    canvas.drawCircle(cx, cy, glowR, glowPaint);

                    activeRingPaint.setStrokeWidth(1.4f * d);
                    canvas.drawCircle(cx, cy, 7.2f * d, activeRingPaint);

                    dotPaint.setColor(COL_EMBER);
                    canvas.drawCircle(cx, cy, 4.4f * d, dotPaint);
                } else if (entryIdx >= 0) {
                    dotPaint.setColor(0x99CBD2E0);
                    if (i % 4 == 0) {
                        float barW = 2.2f * d;
                        float barH = 10f * d;
                        canvas.drawRoundRect(
                                cx - barW * 0.5f, cy - barH * 0.5f,
                                cx + barW * 0.5f, cy + barH * 0.5f,
                                barW * 0.5f, barW * 0.5f, dotPaint);
                    } else {
                        canvas.drawCircle(cx, cy, 2.3f * d, dotPaint);
                    }
                } else {
                    dotPaint.setColor(0x36ABB2BF);
                    canvas.drawCircle(cx, cy, 1.5f * d, dotPaint);
                }
            }
        }
    }
}
