package so.stencil.platform;

import android.animation.Animator;
import android.animation.AnimatorListenerAdapter;
import android.animation.ValueAnimator;
import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PixelFormat;
import android.graphics.RectF;
import android.graphics.Typeface;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.text.TextUtils;
import android.util.DisplayMetrics;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.view.WindowManager;
import android.view.animation.DecelerateInterpolator;

/**
 * Click-through {@code Show -> Do} Ember spotlight overlay for highlighting a
 * normalized screen region without blocking interaction with the app beneath.
 *
 * Lifecycle & security invariants:
 * - Full-screen visual layer uses {@code FLAG_NOT_TOUCHABLE | FLAG_NOT_FOCUSABLE}
 *   so taps pass straight through to the highlighted target element.
 * - A lightweight 1x1 {@code FLAG_WATCH_OUTSIDE_TOUCH} watcher detects any user
 *   tap on screen without intercepting it and gently dissolves the spotlight.
 * - Unconditionally cancels animators and removes both windows on
 *   {@code ACTION_SCREEN_OFF}, biometric lock, or service teardown.
 */
final class OverlaySpotlightView {
    private static final String TAG = "stencil";
    private static final int COL_SCRIM = 0x66000000;
    private static final int COL_EMBER = 0xFFFF8F71;
    private static final int COL_EMBER_GLOW = 0x55FF8F71;
    private static final int COL_PILL_BG = 0xEB181B22;
    private static final int COL_PILL_STROKE = 0x2EFFFFFF;
    private static final int COL_TEXT_PRIMARY = 0xFFF5F6FA;
    private static final long AUTO_DISMISS_MS = 10000L;

    private final Context context;
    private final WindowManager wm;
    private final Handler main = new Handler(Looper.getMainLooper());

    private SpotlightCanvasView visualView;
    private View touchWatcher;
    private ValueAnimator fadeAnim;
    private ValueAnimator pulseAnim;
    private boolean dismissing = false;

    private final Runnable autoDismissRunnable = this::dismissAnimated;

    OverlaySpotlightView(Context context, WindowManager wm) {
        this.context = context;
        this.wm = wm;
    }

    boolean isShowing() {
        return visualView != null;
    }

    /**
     * Shows a click-through Ember spotlight frame around the normalized
     * {@code [0..1]} rectangle {@code (normX, normY, normW, normH)}.
     */
    void show(float normX, float normY, float normW, float normH, String caption) {
        if (wm == null || FloatingAssistantService.isLocked()
                || !FloatingAssistantService.canDrawOverlays(context)) {
            return;
        }
        dismissImmediate();

        DisplayMetrics dm = context.getResources().getDisplayMetrics();
        int screenW = dm.widthPixels;
        int screenH = getRealScreenHeight(dm);
        if (screenW <= 0 || screenH <= 0) {
            return;
        }

        float minW = dp(56);
        float minH = dp(40);
        float pad = dp(8);
        float rawW = Math.max(minW, Math.min(screenW - pad * 2f, normW * screenW));
        float rawH = Math.max(minH, Math.min(screenH - pad * 2f, normH * screenH));
        float left = Math.max(pad, Math.min(screenW - rawW - pad, normX * screenW));
        float top = Math.max(dp(28), Math.min(screenH - rawH - dp(28), normY * screenH));
        RectF target = new RectF(left, top, left + rawW, top + rawH);

        SpotlightCanvasView view = new SpotlightCanvasView(
                context, target, caption != null ? caption.trim() : "");
        WindowManager.LayoutParams lp = new WindowManager.LayoutParams(
                WindowManager.LayoutParams.MATCH_PARENT,
                WindowManager.LayoutParams.MATCH_PARENT,
                overlayType(),
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE
                        | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN
                        | WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS,
                PixelFormat.TRANSLUCENT);
        lp.gravity = Gravity.TOP | Gravity.START;
        if (Build.VERSION.SDK_INT >= 28) {
            lp.layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
        }

        // Tiny passive outside-touch watcher so the user's tap passes through to
        // the app beneath while dissolving the spotlight cleanly.
        View watcher = new View(context);
        watcher.setOnTouchListener((v, ev) -> {
            if (ev.getActionMasked() == MotionEvent.ACTION_OUTSIDE
                    || ev.getActionMasked() == MotionEvent.ACTION_DOWN) {
                main.postDelayed(this::dismissAnimated, 110L);
            }
            return false;
        });
        WindowManager.LayoutParams wlp = new WindowManager.LayoutParams(
                1,
                1,
                overlayType(),
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                        | WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH,
                PixelFormat.TRANSLUCENT);
        wlp.gravity = Gravity.TOP | Gravity.START;
        wlp.x = 0;
        wlp.y = 0;

        try {
            wm.addView(view, lp);
            visualView = view;
            try {
                wm.addView(watcher, wlp);
                touchWatcher = watcher;
            } catch (Exception ignored) {
            }
            dismissing = false;
            startEntranceAndPulse(view);
            main.removeCallbacks(autoDismissRunnable);
            main.postDelayed(autoDismissRunnable, AUTO_DISMISS_MS);
        } catch (Exception e) {
            Log.w(TAG, "failed to attach spotlight overlay", e);
            dismissImmediate();
        }
    }

    /** Smoothly dissolves the spotlight (or removes immediately under reduced motion). */
    void dismissAnimated() {
        main.removeCallbacks(autoDismissRunnable);
        if (visualView == null || dismissing) {
            return;
        }
        dismissing = true;
        cancelAnimators();
        if (FloatingAssistantService.isReducedMotion(context)) {
            dismissImmediate();
            return;
        }
        final SpotlightCanvasView target = visualView;
        fadeAnim = ValueAnimator.ofFloat(target.getAlpha(), 0f);
        fadeAnim.setDuration(190L);
        fadeAnim.setInterpolator(new DecelerateInterpolator());
        fadeAnim.addUpdateListener(a -> {
            if (visualView != null) {
                visualView.setAlpha((Float) a.getAnimatedValue());
            }
        });
        fadeAnim.addListener(new AnimatorListenerAdapter() {
            private boolean cancelled;

            @Override
            public void onAnimationCancel(Animator animation) {
                cancelled = true;
            }

            @Override
            public void onAnimationEnd(Animator animation) {
                if (!cancelled) {
                    dismissImmediate();
                }
            }
        });
        fadeAnim.start();
    }

    /** Immediately cancels animators and detaches all spotlight windows. */
    void dismissImmediate() {
        main.removeCallbacks(autoDismissRunnable);
        cancelAnimators();
        dismissing = false;
        if (touchWatcher != null && wm != null) {
            try {
                wm.removeView(touchWatcher);
            } catch (Exception ignored) {
            }
            touchWatcher = null;
        }
        if (visualView != null && wm != null) {
            try {
                wm.removeView(visualView);
            } catch (Exception ignored) {
            }
            visualView = null;
        }
    }

    private void startEntranceAndPulse(SpotlightCanvasView view) {
        cancelAnimators();
        if (FloatingAssistantService.isReducedMotion(context)) {
            view.setAlpha(1f);
            view.setPulse(1f);
            return;
        }
        view.setAlpha(0f);
        fadeAnim = ValueAnimator.ofFloat(0f, 1f);
        fadeAnim.setDuration(220L);
        fadeAnim.setInterpolator(new DecelerateInterpolator());
        fadeAnim.addUpdateListener(a -> {
            if (visualView != null) {
                visualView.setAlpha((Float) a.getAnimatedValue());
            }
        });
        fadeAnim.start();

        pulseAnim = ValueAnimator.ofFloat(0f, 1f);
        pulseAnim.setDuration(1500L);
        pulseAnim.setRepeatMode(ValueAnimator.REVERSE);
        pulseAnim.setRepeatCount(ValueAnimator.INFINITE);
        pulseAnim.addUpdateListener(a -> {
            if (visualView != null) {
                visualView.setPulse((Float) a.getAnimatedValue());
            }
        });
        pulseAnim.start();
    }

    private void cancelAnimators() {
        if (fadeAnim != null) {
            fadeAnim.cancel();
            fadeAnim = null;
        }
        if (pulseAnim != null) {
            pulseAnim.cancel();
            pulseAnim = null;
        }
    }

    private int getRealScreenHeight(DisplayMetrics dm) {
        if (Build.VERSION.SDK_INT >= 30 && wm != null) {
            try {
                return wm.getCurrentWindowMetrics().getBounds().height();
            } catch (Throwable ignored) {
            }
        }
        return dm.heightPixels;
    }

    private int overlayType() {
        return Build.VERSION.SDK_INT >= 26
                ? WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
                : WindowManager.LayoutParams.TYPE_PHONE;
    }

    private float dp(float value) {
        return TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, value, context.getResources().getDisplayMetrics());
    }

    /** Full-screen canvas drawing the soft scrim cutout, glowing Ember ring, and optional caption pill. */
    private static final class SpotlightCanvasView extends View {
        private final RectF target;
        private final String caption;
        private final Paint scrimPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint haloPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint ringPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint pillBgPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint pillStrokePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint textPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Path cutoutPath = new Path();
        private final RectF haloRect = new RectF();
        private final RectF pillRect = new RectF();
        private float pulse = 0.5f;

        SpotlightCanvasView(Context context, RectF target, String caption) {
            super(context);
            this.target = target;
            this.caption = caption;

            scrimPaint.setStyle(Paint.Style.FILL);
            scrimPaint.setColor(COL_SCRIM);

            haloPaint.setStyle(Paint.Style.STROKE);
            haloPaint.setColor(COL_EMBER_GLOW);

            ringPaint.setStyle(Paint.Style.STROKE);
            ringPaint.setColor(COL_EMBER);

            pillBgPaint.setStyle(Paint.Style.FILL);
            pillBgPaint.setColor(COL_PILL_BG);

            pillStrokePaint.setStyle(Paint.Style.STROKE);
            pillStrokePaint.setColor(COL_PILL_STROKE);

            textPaint.setColor(COL_TEXT_PRIMARY);
            textPaint.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
            float d = context.getResources().getDisplayMetrics().density;
            textPaint.setTextSize(13f * d);
        }

        void setPulse(float pulse) {
            this.pulse = Math.max(0f, Math.min(1f, pulse));
            invalidate();
        }

        @Override
        protected void onDraw(Canvas canvas) {
            int w = getWidth();
            int h = getHeight();
            if (w <= 0 || h <= 0) {
                return;
            }
            float d = getResources().getDisplayMetrics().density;
            float corner = 18f * d;

            // Subtle dark scrim strictly outside the rounded spotlight rect.
            cutoutPath.reset();
            cutoutPath.setFillType(Path.FillType.EVEN_ODD);
            cutoutPath.addRect(0f, 0f, w, h, Path.Direction.CW);
            cutoutPath.addRoundRect(target, corner, corner, Path.Direction.CCW);
            canvas.drawPath(cutoutPath, scrimPaint);

            // Soft breathing Ember outer halo.
            float spread = (3.5f + pulse * 3.0f) * d;
            haloRect.set(
                    target.left - spread,
                    target.top - spread,
                    target.right + spread,
                    target.bottom + spread);
            haloPaint.setStrokeWidth((4.5f + pulse * 2.0f) * d);
            haloPaint.setAlpha(Math.round(52f + pulse * 44f));
            canvas.drawRoundRect(haloRect, corner + spread * 0.5f, corner + spread * 0.5f, haloPaint);

            // Crisp Ember spotlight border.
            ringPaint.setStrokeWidth(2.0f * d);
            ringPaint.setAlpha(Math.round(215f + pulse * 40f));
            canvas.drawRoundRect(target, corner, corner, ringPaint);

            // Optional calm short Russian caption pill placed cleanly above or below target.
            if (!TextUtils.isEmpty(caption)) {
                float textW = textPaint.measureText(caption);
                float maxPillW = Math.max(80f * d, w - 32f * d);
                String drawText = caption;
                if (textW + 24f * d > maxPillW) {
                    int maxChars = Math.max(8, (int) (caption.length() * ((maxPillW - 28f * d) / Math.max(1f, textW))));
                    if (maxChars < caption.length()) {
                        drawText = caption.substring(0, maxChars - 1) + "…";
                        textW = textPaint.measureText(drawText);
                    }
                }
                float pillW = textW + 24f * d;
                float pillH = 30f * d;
                float px = Math.max(16f * d, Math.min(w - pillW - 16f * d, target.centerX() - pillW * 0.5f));
                boolean placeAbove = target.top > pillH + 56f * d;
                float py = placeAbove ? (target.top - pillH - 12f * d) : (target.bottom + 12f * d);
                py = Math.max(36f * d, Math.min(h - pillH - 24f * d, py));
                pillRect.set(px, py, px + pillW, py + pillH);

                float pr = pillH * 0.5f;
                canvas.drawRoundRect(pillRect, pr, pr, pillBgPaint);
                pillStrokePaint.setStrokeWidth(Math.max(1f, d));
                canvas.drawRoundRect(pillRect, pr, pr, pillStrokePaint);

                Paint.FontMetrics fm = textPaint.getFontMetrics();
                float ty = pillRect.centerY() - (fm.ascent + fm.descent) * 0.5f;
                canvas.drawText(drawText, px + 12f * d, ty, textPaint);
            }
        }
    }
}
