package so.stencil.platform;

import android.app.Activity;
import android.app.Dialog;
import android.content.Intent;
import android.net.Uri;
import android.util.Base64;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.webkit.JavascriptInterface;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.util.concurrent.atomic.AtomicReference;
import org.json.JSONObject;

/** A single bundled document, never a general browser. No URL, filesystem
 * path, executable HTML or intent comes from a clip or the JS interface. */
final class G2Replay {
    static final int PICK = 0x4732;
    private final StencilActivity activity;
    private final AtomicReference<String> edit = new AtomicReference<>();
    private volatile Dialog dialog;
    private volatile boolean opening;
    private WebView web;
    private ValueCallback<Uri[]> chooser;
    private final Exports exports = new Exports();

    G2Replay(StencilActivity activity) { this.activity = activity; }

    void open(String html) {
        opening = true;
        activity.runOnUiThread(() -> {
            try { show(html); } finally { opening = false; }
        });
    }

    private void show(String html) {
        if (activity.isAppLocked() || activity.isFinishing() || activity.isDestroyed() || dialog != null) return;
        Dialog panel = new Dialog(activity, android.R.style.Theme_Material_NoActionBar);
        panel.getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        WebView page = new WebView(activity);
        page.setBackgroundColor(0xff101214);
        page.getSettings().setAllowFileAccess(false);
        page.getSettings().setAllowContentAccess(false);
        page.getSettings().setBlockNetworkLoads(true);
        page.getSettings().setJavaScriptEnabled(true);
        page.getSettings().setMediaPlaybackRequiresUserGesture(false);
        page.setWebViewClient(new WebViewClient() {
            @Override public boolean shouldOverrideUrlLoading(WebView v, WebResourceRequest r) { return true; }
            @Override public boolean shouldOverrideUrlLoading(WebView v, String url) { return true; }
        });
        page.setWebChromeClient(new WebChromeClient() {
            @Override public boolean onShowFileChooser(WebView v, ValueCallback<Uri[]> callback,
                                                       FileChooserParams params) {
                if (chooser != null || activity.isAppLocked()) return false;
                Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE);
                boolean video = false;
                for (String type : params.getAcceptTypes()) video |= type.contains("video/");
                intent.setType(video ? "*/*" : "image/*");
                if (video) intent.putExtra(Intent.EXTRA_MIME_TYPES, new String[]{"image/*", "video/*"});
                try {
                    chooser = callback;
                    activity.startActivityForResult(intent, PICK);
                    return true;
                } catch (android.content.ActivityNotFoundException e) {
                    chooser = null;
                    return false;
                }
            }
        });
        dialog = panel;
        web = page;
        page.addJavascriptInterface(exports, "TernReplay");
        panel.setContentView(page, new ViewGroup.LayoutParams(-1, -1));
        panel.setOnDismissListener(d -> {
            dialog = null;
            web = null;
            edit.set(null);
            picked(Activity.RESULT_CANCELED, null);
            page.removeJavascriptInterface("TernReplay");
            page.destroy();
            exports.abort();
        });
        panel.show();
        page.loadDataWithBaseURL("https://replay.invalid/", html, "text/html", "UTF-8", null);
    }

    void dismiss() {
        if (dialog != null) dialog.dismiss();
    }

    void picked(int result, Intent data) {
        if (chooser == null) return;
        ValueCallback<Uri[]> waiting = chooser;
        chooser = null;
        Uri uri = result == Activity.RESULT_OK && data != null ? data.getData() : null;
        boolean valid = uri != null && "content".equals(uri.getScheme()) && !activity.isAppLocked()
                && uri.getAuthority() != null && !uri.getAuthority().startsWith(activity.getPackageName());
        waiting.onReceiveValue(valid ? new Uri[]{uri} : null);
    }

    String poll(String status) {
        if (opening) return "";
        if (dialog == null || activity.isAppLocked()) return "closed";
        if (!status.isEmpty()) activity.runOnUiThread(() -> {
            if (web != null) web.evaluateJavascript("window.replayStatus(" + JSONObject.quote(status) + ")", null);
        });
        String pending = edit.getAndSet(null);
        return pending == null ? "" : pending;
    }

    private final class Exports {
        private File file;
        private FileOutputStream out;
        private int remaining;

        @JavascriptInterface public boolean submit(String json) {
            return !activity.isAppLocked() && dialog != null && json != null && json.length() <= 200000
                    && edit.compareAndSet(null, json);
        }
        @JavascriptInterface public void close() { activity.runOnUiThread(G2Replay.this::dismiss); }

        @JavascriptInterface public synchronized void abort() {
            if (out != null) try { out.close(); } catch (IOException ignored) { }
            if (file != null) file.delete();
            out = null;
            file = null;
        }

        @JavascriptInterface public synchronized boolean begin(String ext, int size) {
            abort();
            if (activity.isAppLocked() || dialog == null || size <= 0 || size > 48 * 1024 * 1024
                    || !("gif".equals(ext) || "png".equals(ext) || "mp4".equals(ext))) return false;
            try {
                File dir = new File(activity.getCacheDir(), "g2-media");
                if (!dir.isDirectory() && !dir.mkdirs()) return false;
                File[] stale = dir.listFiles();
                if (stale != null) for (File old : stale) {
                    if (old.lastModified() < System.currentTimeMillis() - 86400000L) old.delete();
                }
                file = File.createTempFile("G2-Replay-", "." + ext, dir);
                out = new FileOutputStream(file);
                remaining = size;
                return true;
            } catch (IOException e) { abort(); return false; }
        }

        @JavascriptInterface public synchronized boolean append(String data) {
            if (out == null || data == null || data.length() > 65536 || activity.isAppLocked()) return false;
            try {
                byte[] bytes = Base64.decode(data, Base64.NO_WRAP);
                if (bytes.length > remaining) { abort(); return false; }
                out.write(bytes);
                remaining -= bytes.length;
                return true;
            } catch (IOException | IllegalArgumentException e) { abort(); return false; }
        }

        @JavascriptInterface public synchronized boolean finish() {
            if (out == null || remaining != 0 || activity.isAppLocked()) { abort(); return false; }
            try { out.close(); } catch (IOException e) { abort(); return false; }
            final File ready = file;
            out = null;
            file = null;
            activity.runOnUiThread(() -> {
                if (dialog != null && !activity.isAppLocked()) {
                    activity.share("G2 Replay", "", new String[]{ready.getAbsolutePath()});
                } else ready.delete();
            });
            return true;
        }
    }
}
