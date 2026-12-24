package so.stencil.platform;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.text.TextUtils;
import android.util.Log;
import android.widget.Toast;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.util.ArrayList;

/**
 * Translucent headless Android Share Target that forwards shared text/URLs and
 * images (e.g. from messaging or image-browsing apps) directly into the floating
 * overlay card without bringing the main activity to the foreground.
 */
public final class QuickShareActivity extends Activity {
    private static final String TAG = "stencil";
    private static final int MAX_IMAGES = 4;
    private static final long MAX_IMAGE_BYTES = 15L * 1024L * 1024L;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        handleShareIntent(getIntent());
        finish();
    }

    private void handleShareIntent(Intent intent) {
        if (intent == null) {
            return;
        }
        if (FloatingAssistantService.isLocked()) {
            Toast.makeText(this, "Сначала разблокируйте приложение", Toast.LENGTH_SHORT).show();
            return;
        }
        boolean directToDesktop = intent.getComponent() != null
                && intent.getComponent().getClassName().endsWith("QuickShareDesktopAlias");
        if (!directToDesktop && !FloatingAssistantService.canDrawOverlays(this)) {
            Toast.makeText(this, "Включите «Поверх других приложений» в Настройках", Toast.LENGTH_LONG).show();
            return;
        }
        String action = intent.getAction();
        String sharedText = "";
        String subjectText = "";
        ArrayList<String> imagePaths = new ArrayList<>();

        CharSequence subject = intent.getCharSequenceExtra(Intent.EXTRA_SUBJECT);
        CharSequence text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT);
        if (!TextUtils.isEmpty(subject)) {
            subjectText = subject.toString().trim();
        }
        if (!TextUtils.isEmpty(subject) && !TextUtils.isEmpty(text)) {
            sharedText = subjectText + "\n" + text.toString().trim();
        } else if (!TextUtils.isEmpty(text)) {
            sharedText = text.toString().trim();
        } else if (!TextUtils.isEmpty(subject)) {
            sharedText = subjectText;
        }

        if (directToDesktop) {
            if (sharedText.isEmpty()) {
                Toast.makeText(this, "Нет текста или ссылки для отправки", Toast.LENGTH_SHORT).show();
                return;
            }
            OverlayActionsHelper.HandoffPayload payload =
                    OverlayActionsHelper.buildHandoffPayload(sharedText, "", "", subjectText);
            FloatingAssistantService.handoffToDesktop(
                    this, "open_and_analyze", payload.title, payload.text, payload.url, "");
            return;
        }

        if (Intent.ACTION_SEND.equals(action)) {
            Uri stream = intent.getParcelableExtra(Intent.EXTRA_STREAM);
            if (stream != null) {
                String copied = copySharedImage(stream, 0);
                if (copied != null) {
                    imagePaths.add(copied);
                }
            }
        } else if (Intent.ACTION_SEND_MULTIPLE.equals(action)) {
            ArrayList<Uri> streams = intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
            if (streams != null) {
                for (int i = 0; i < streams.size() && imagePaths.size() < MAX_IMAGES; i++) {
                    String copied = copySharedImage(streams.get(i), i);
                    if (copied != null) {
                        imagePaths.add(copied);
                    }
                }
            }
        }

        if (sharedText.isEmpty() && imagePaths.isEmpty()) {
            return;
        }
        FloatingAssistantService.openWithShare(this, sharedText, imagePaths);
    }

    private String copySharedImage(Uri uri, int index) {
        if (uri == null) {
            return null;
        }
        String mime = getContentResolver().getType(uri);
        if (mime != null && !mime.startsWith("image/")) {
            return null;
        }
        String ext = ".png";
        if (mime != null) {
            if (mime.contains("jpeg") || mime.contains("jpg")) {
                ext = ".jpg";
            } else if (mime.contains("webp")) {
                ext = ".webp";
            } else if (mime.contains("gif")) {
                ext = ".gif";
            }
        }
        File dir = new File(getCacheDir(), "overlay_share");
        if (!dir.exists() && !dir.mkdirs()) {
            return null;
        }
        File outFile = new File(dir, "share_" + System.currentTimeMillis() + "_" + index + ext);
        try (InputStream in = getContentResolver().openInputStream(uri);
             FileOutputStream out = new FileOutputStream(outFile)) {
            if (in == null) {
                return null;
            }
            byte[] buf = new byte[16384];
            long total = 0;
            int n;
            while ((n = in.read(buf)) > 0) {
                total += n;
                if (total > MAX_IMAGE_BYTES) {
                    outFile.delete();
                    return null;
                }
                out.write(buf, 0, n);
            }
            return outFile.getAbsolutePath();
        } catch (Exception e) {
            Log.w(TAG, "failed to copy shared image", e);
            outFile.delete();
            return null;
        }
    }
}
