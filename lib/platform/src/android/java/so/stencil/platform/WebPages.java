package so.stencil.platform;

import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Path;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.graphics.Region;
import android.os.Build;
import android.util.Log;
import android.util.LongSparseArray;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.WindowManager;
import android.webkit.CookieManager;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebStorage;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;

import java.net.URI;
import java.net.URISyntaxException;

/** Activity-owned browser panels. All operations, including WebView callbacks, run on the UI thread. */
final class WebPages {
    // WebCommand in android/host.rs.
    private static final int CREATE = 1, NAVIGATE = 2, SHOW = 3, HIDE = 4, FOCUS = 5, BLUR = 6,
            BACK = 7, FORWARD = 8, RELOAD = 9, STOP = 10, DESTROY = 11, CLEAR = 12;
    // native_web_event in android/ime.rs.
    private static final int TITLE = 1, URL = 2, PROGRESS = 3, HISTORY = 4, PAINTED = 5,
            FAILED = 6, RENDERER_GONE = 7, FOCUSED = 8, DOWN = 9, UP = 10, BLOCKED = 11,
            UNAVAILABLE = 12, SYSTEM_BACK = 13;

    private final StencilActivity activity;
    private final LongSparseArray<Panel> pages = new LongSparseArray<>();
    private long[] paintOrder = new long[0];
    private boolean active;
    private boolean destroyed;

    WebPages(StencilActivity activity) {
        this.activity = activity;
    }

    // The host can pass arbitrary text. Neither this path nor a page's redirects
    // may run javascript: in another document, load local files or launch intents.
    static boolean canLoad(String address) {
        if ("about:blank".equals(address)) return true;
        if (address == null) return false;
        try {
            URI uri = new URI(address);
            return ("https".equalsIgnoreCase(uri.getScheme()) || "http".equalsIgnoreCase(uri.getScheme()))
                    && uri.getRawAuthority() != null && !uri.getRawAuthority().contains("@");
        } catch (URISyntaxException invalid) {
            return false;
        }
    }

    /** Navigation and visibility have independent lifetimes. In particular,
     * a commit while the tab is hidden must not reopen it. Android may issue
     * both progress and finish callbacks after a main-frame error. */
    static final class PageState {
        final boolean supported;
        boolean visible;
        boolean failed;
        String address;

        PageState(boolean supported) {
            this.supported = supported;
        }

        boolean show(boolean active, boolean locked, float alpha) {
            return supported && visible && active && !locked && !failed && alpha > 0;
        }

        boolean navigate(String url) {
            if (!supported) return false;
            address = url;
            failed = !canLoad(url);
            return !failed;
        }

        boolean commit(String url) {
            if (!supported || failed || !canLoad(url)) return false;
            address = url;
            return true;
        }
    }

    void setActive(boolean on) {
        active = on;
        if (on) {
            // Resume back to front: the native paint order need not change on unlock.
            for (long id : paintOrder) {
                Panel page = pages.get(id);
                if (page != null) page.sync();
            }
        } else {
            for (int i = 0; i < pages.size(); i++) pages.valueAt(i).detach();
        }
    }

    boolean takesFocus() {
        for (int i = 0; i < pages.size(); i++) {
            Panel page = pages.valueAt(i);
            if (page.attached && page.focused) return true;
        }
        return false;
    }

    void destroy() {
        destroyed = true;
        for (int i = 0; i < pages.size(); i++) pages.valueAt(i).dispose();
        pages.clear();
    }

    void place(long id, int left, int top, int right, int bottom, float[] look) {
        Panel page = pages.get(id);
        if (page == null) return;
        page.bounds.set(left, top, right, bottom);
        if (look != null) page.look = look;
        page.arrange();
    }

    void order(long[] order) {
        paintOrder = order;
        if (order.length > 1) restack(0);
    }

    // Sibling panels stack in add order. When a lower panel returns (e.g.
    // after an error) bring back only the attached panels that belong above it.
    private void restack(long after) {
        boolean above = after == 0;
        for (long id : paintOrder) {
            if (above) {
                Panel page = pages.get(id);
                if (page != null && page.attached) {
                    page.detach();
                    page.attach();
                }
            }
            if (id == after) above = true;
        }
    }

    void command(long id, int op, String url) {
        if (destroyed) return;
        if (op == CLEAR) {
            CookieManager.getInstance().removeAllCookies(null);
            WebStorage.getInstance().deleteAllData();
            for (int i = 0; i < pages.size(); i++) {
                WebView web = pages.valueAt(i).web;
                if (web != null) {
                    web.clearCache(true); // The cache, like the cookie jar, is shared.
                    break;
                }
            }
            return;
        }
        if (op == CREATE) pages.put(id, new Panel(id, url != null));
        Panel page = pages.get(id);
        if (page == null) return;
        WebView web = page.web;
        switch (op) {
            case CREATE:
            case NAVIGATE: page.load(url); break;
            case SHOW:
            case HIDE: page.state.visible = op == SHOW; page.sync(); break;
            case FOCUS:
            case BLUR: page.focus(op == FOCUS); break;
            case BACK: page.travel(-1); break;
            case FORWARD: page.travel(1); break;
            case RELOAD:
                if (web == null || page.state.failed) page.load(page.state.address);
                else web.reload();
                break;
            case STOP:
                if (web != null) web.stopLoading();
                page.report(PROGRESS, 100, null);
                break;
            case DESTROY:
                pages.remove(id);
                page.dispose();
                break;
            default: throw new IllegalArgumentException("unknown WebView command");
        }
    }

    // Reflow inside a smaller viewport, then scale it back to the panel's size.
    // This also works for pages which disable user pinch zoom.
    static int viewportPixels(int pixels, float zoom) {
        return Math.max(1, zoom > 0 ? Math.round(pixels / zoom) : pixels);
    }

    /** A native surface can't draw or hit-test Java children. An attached panel
     * owns both, but only inside the clipped browser rectangle. No overlay permission. */
    private final class Panel extends FrameLayout {
        final long id;
        final WindowManager windows = activity.getWindowManager();
        final WindowManager.LayoutParams window = new WindowManager.LayoutParams();
        final Rect bounds = new Rect();
        final Rect clip = new Rect();
        final Path mask = new Path();
        final Region touches = new Region();
        float[] look;
        final PageState state;
        boolean focused, attached;
        WebView web;

        Panel(long id, boolean supported) {
            super(activity);
            this.id = id;
            state = new PageState(supported);
            window.type = WindowManager.LayoutParams.TYPE_APPLICATION_PANEL;
            window.format = PixelFormat.TRANSLUCENT;
            window.gravity = Gravity.TOP | Gravity.LEFT;
            window.softInputMode = WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE;
            window.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            if (Build.VERSION.SDK_INT >= 30) window.setFitInsetsTypes(0);
        }

        void report(int event, int value, String text) {
            if (!destroyed && pages.get(id) == this) {
                StencilActivity.nativeWebEvent(id, event, value, text);
            }
        }

        void fail(int event, String message) {
            state.failed = true;
            detach();
            report(event, 0, message);
        }

        void load(String url) {
            if (!state.navigate(url)) {
                // A rejected address is not a renderer failure. Keep history
                // available to Back and Forward, but hide the old document.
                if (web != null) web.stopLoading();
                fail(state.supported ? BLOCKED : UNAVAILABLE, null);
                return;
            }
            try {
                if (web == null) createView();
                web.loadUrl(url);
                sync();
            } catch (RuntimeException | LinkageError unavailable) {
                Log.w("StencilWeb", "Cannot start Android WebView", unavailable);
                dispose();
                fail(UNAVAILABLE, null);
            }
        }

        void travel(int step) {
            if (web == null || !web.canGoBackOrForward(step)) return;
            if (state.failed) {
                // A same-document history jump need not call onPageStarted.
                state.failed = false;
                report(PROGRESS, 0, null);
            }
            web.goBackOrForward(step);
        }

        private void createView() {
            WebView view = new WebView(activity);
            web = view;
            view.setPivotX(0);
            view.setPivotY(0);
            WebSettings settings = view.getSettings();
            settings.setAllowFileAccess(false);
            settings.setAllowContentAccess(false);
            settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
            settings.setJavaScriptEnabled(true);
            settings.setDomStorageEnabled(true);
            settings.setUseWideViewPort(true);
            settings.setLoadWithOverviewMode(true);
            settings.setBuiltInZoomControls(true);
            settings.setDisplayZoomControls(false);
            // No JavascriptInterface, permission grants, external intents or TLS overrides.
            view.setWebViewClient(new Client());
            view.setWebChromeClient(new WebChromeClient() {
                @Override public void onProgressChanged(WebView source, int progress) {
                    if (source == web && !state.failed) report(PROGRESS, progress, null);
                }

                @Override public void onReceivedTitle(WebView source, String title) {
                    if (source == web && !state.failed) report(TITLE, 0, title == null ? "" : title);
                }
            });
            view.setOnScrollChangeListener((source, x, y, oldX, oldY) -> {
                if (source == web && y != oldY && attached) {
                    report(y > oldY ? DOWN : UP, Math.round(y / getResources().getDisplayMetrics().density), null);
                }
            });
            addView(view, new FrameLayout.LayoutParams(1, 1, Gravity.TOP | Gravity.LEFT));
            if (look != null) arrange();
        }

        final class Client extends WebViewClient {
            @Override public boolean shouldOverrideUrlLoading(WebView source, WebResourceRequest request) {
                return !canLoad(request.getUrl().toString());
            }

            @Override public void onPageStarted(WebView source, String url, Bitmap icon) {
                if (source != web || state.failed) return;
                if (!state.navigate(url)) {
                    source.stopLoading();
                    fail(BLOCKED, null);
                    return;
                }
                report(PROGRESS, 0, null);
                sync();
            }

            @Override public void doUpdateVisitedHistory(WebView source, String url, boolean reload) {
                if (source != web || !state.commit(url)) return;
                report(URL, 0, url);
                history(source);
                if (!attached) sync();
                if (source.getProgress() == 100) report(PROGRESS, 100, null);
            }

            @Override public void onPageCommitVisible(WebView source, String url) {
                if (source == web && !state.failed) report(PAINTED, 0, null);
            }

            @Override public void onPageFinished(WebView source, String url) {
                if (source != web || state.failed || url == null || !url.equals(source.getUrl())) return;
                history(source);
                report(PROGRESS, 100, null);
            }

            private void history(WebView source) {
                report(HISTORY, (source.canGoBack() ? 1 : 0) | (source.canGoForward() ? 2 : 0), null);
            }

            @Override public void onReceivedError(WebView source, WebResourceRequest request, WebResourceError error) {
                if (source != web || !request.isForMainFrame()) return;
                String address = request.getUrl().toString();
                if (state.commit(address)) report(URL, 0, address);
                history(source);
                fail(FAILED, error.getDescription().toString());
            }

            @Override public boolean onRenderProcessGone(WebView source, RenderProcessGoneDetail detail) {
                if (source == web) {
                    dispose(); // A WebView whose renderer exited may not be reused, even for reload.
                    report(HISTORY, 0, null);
                    fail(RENDERER_GONE, null);
                }
                return true;
            }
        }

        void arrange() {
            if (look == null) return;
            clip.set(bounds);
            if (look[9] > look[7] && look[10] > look[8]
                    && !clip.intersect(Math.round(look[7]), Math.round(look[8]),
                            Math.round(look[9]), Math.round(look[10]))) clip.setEmpty();
            window.x = clip.left;
            window.y = clip.top;
            window.width = clip.width();
            window.height = clip.height();
            window.alpha = look[0];
            int x = bounds.left - clip.left, y = bounds.top - clip.top;
            if (web != null) {
                FrameLayout.LayoutParams box = (FrameLayout.LayoutParams) web.getLayoutParams();
                box.width = viewportPixels(bounds.width(), look[11]);
                box.height = viewportPixels(bounds.height(), look[11]);
                web.setScaleX((float) bounds.width() / box.width);
                web.setScaleY((float) bounds.height() / box.height);
                box.leftMargin = x;
                box.topMargin = y;
                web.setLayoutParams(box);
                web.setVerticalScrollBarEnabled(look[2] != 0);
                web.setHorizontalScrollBarEnabled(look[2] != 0);
            }
            mask.rewind();
            mask.addRoundRect(x, y, x + bounds.width(), y + bounds.height(), new float[] {
                    look[3], look[3], look[4], look[4], look[5], look[5], look[6], look[6]
            }, Path.Direction.CW);
            touches.setPath(mask, new Region(0, 0, clip.width(), clip.height()));
            for (int i = 12; i < look.length; i += 4) {
                touches.op((int) Math.floor(look[i]) - clip.left, (int) Math.floor(look[i + 1]) - clip.top,
                        (int) Math.ceil(look[i + 2]) - clip.left, (int) Math.ceil(look[i + 3]) - clip.top,
                        Region.Op.DIFFERENCE);
            }
            if (look.length > 12) touches.getBoundaryPath(mask);
            sync();
            updateTouches();
            invalidate();
        }

        @Override protected void dispatchDraw(Canvas canvas) {
            int saved = canvas.save();
            canvas.clipPath(mask);
            super.dispatchDraw(canvas);
            canvas.restoreToCount(saved);
        }

        @Override protected void onAttachedToWindow() {
            super.onAttachedToWindow();
            updateTouches();
        }

        private void updateTouches() {
            if (Build.VERSION.SDK_INT >= 33 && getRootSurfaceControl() != null) {
                getRootSurfaceControl().setTouchableRegion(touches);
            }
        }

        void sync() {
            // Before API 33 there is no public input region API. Never swallow
            // a tap intended for a floating native control in a hole.
            if (!state.show(active, activity.isAppLocked(), window.alpha) || web == null || look == null
                    || touches.isEmpty() || (look.length > 12 && Build.VERSION.SDK_INT < 33)
                    || activity.isFinishing() || destroyed) {
                detach();
                return;
            }
            boolean input = look[1] != 0;
            window.flags = WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                    | WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED
                    | WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH
                    | (input ? 0 : WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE)
                    | (input && focused ? 0 : WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE);
            if (attached) {
                windows.updateViewLayout(this, window);
            } else {
                attach();
                if (!attached) return;
                restack(id);
            }
            if (input && focused) web.requestFocus();
            else web.clearFocus();
        }

        void attach() {
            window.token = activity.getWindow().getDecorView().getWindowToken();
            if (window.token == null) return;
            try {
                windows.addView(this, window);
            } catch (WindowManager.BadTokenException closing) {
                fail(UNAVAILABLE, null);
                return;
            }
            attached = true;
            web.onResume();
        }

        void focus(boolean on) {
            if (focused == on) return;
            focused = on;
            if (attached) sync();
        }

        @Override public boolean dispatchTouchEvent(MotionEvent event) {
            if (event.getActionMasked() == MotionEvent.ACTION_OUTSIDE) {
                if (focused) {
                    focus(false);
                    report(FOCUSED, 0, null);
                }
                return false;
            }
            if (event.getActionMasked() == MotionEvent.ACTION_DOWN && !focused) {
                focus(true);
                report(FOCUSED, 1, null);
            }
            return super.dispatchTouchEvent(event);
        }

        @Override public boolean dispatchKeyEvent(KeyEvent event) {
            if (event.getKeyCode() != KeyEvent.KEYCODE_BACK) return super.dispatchKeyEvent(event);
            if (event.getAction() == KeyEvent.ACTION_UP && !event.isCanceled()) {
                if (web != null && web.canGoBack()) web.goBack();
                else report(SYSTEM_BACK, 0, null);
            }
            return true;
        }

        void detach() {
            if (!attached) return;
            attached = false;
            windows.removeViewImmediate(this);
            if (web != null) web.onPause();
        }

        void dispose() {
            WebView old = web;
            web = null;
            detach();
            if (old != null) {
                removeView(old);
                old.destroy();
            }
        }
    }
}
