package so.stencil.platform;

import android.app.Activity;
import android.content.ClipData;
import android.content.ContentResolver;
import android.content.Intent;
import android.content.pm.ProviderInfo;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.os.Bundle;
import android.text.TextUtils;
import android.util.Log;
import android.widget.Toast;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.util.ArrayList;
import java.util.LinkedHashSet;

/**
 * Translucent headless Android Share Target that forwards shared text/URLs and
 * up to 4 images (single {@code ACTION_SEND} or multi-item {@code ACTION_SEND_MULTIPLE})
 * directly into either the floating overlay card or the encrypted desktop handoff
 * outbox without bringing the main activity to the foreground.
 */
public final class QuickShareActivity extends Activity {
    private static final String TAG = "stencil";
    private static final int MAX_IMAGES = OutboxCryptoStore.MAX_ATTACHMENTS;
    private static final long MAX_RAW_READ_BYTES = 24L * 1024L * 1024L;
    private static final int MAX_ATTACHMENT_BYTES = OutboxCryptoStore.MAX_ATTACHMENT_BYTES;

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
        String subjectText = extractExtraText(intent.getCharSequenceExtra(Intent.EXTRA_SUBJECT));
        String bodyText = extractBodyText(intent, action);
        String sharedText;
        if (!subjectText.isEmpty() && !bodyText.isEmpty() && !bodyText.startsWith(subjectText)) {
            sharedText = subjectText + "\n" + bodyText;
        } else if (!bodyText.isEmpty()) {
            sharedText = bodyText;
        } else {
            sharedText = subjectText;
        }

        ArrayList<String> imagePaths = collectSharedImages(intent, action);
        if (sharedText.isEmpty() && imagePaths.isEmpty()) {
            if (directToDesktop) {
                Toast.makeText(this, "Нет текста или фото для отправки", Toast.LENGTH_SHORT).show();
            }
            return;
        }

        if (directToDesktop) {
            OverlayActionsHelper.HandoffPayload payload =
                    OverlayActionsHelper.buildHandoffPayload(sharedText, "", "", subjectText);
            String title = payload.title;
            if ((title == null || title.isEmpty() || "С телефона".equals(title)) && !imagePaths.isEmpty()) {
                title = imagePaths.size() == 1
                        ? "Фото с телефона"
                        : ("Фото с телефона (" + imagePaths.size() + ")");
            }
            FloatingAssistantService.handoffToDesktopWithAttachments(
                    this,
                    "open_and_analyze",
                    title,
                    payload.text,
                    payload.url,
                    "",
                    "auto",
                    0L,
                    "",
                    "agy",
                    false,
                    imagePaths,
                    true);
            String toast = imagePaths.isEmpty()
                    ? "Отправляю на комп…"
                    : ("Отправляю на комп · " + imagePaths.size() + " фото…");
            Toast.makeText(this, toast, Toast.LENGTH_SHORT).show();
            return;
        }

        String sourcePkg = "";
        try {
            Uri ref = getReferrer();
            if (ref != null && "android-app".equals(ref.getScheme()) && ref.getHost() != null) {
                sourcePkg = ref.getHost();
            }
        } catch (RuntimeException ignored) {
        }
        FloatingAssistantService.openWithShare(this, sharedText, imagePaths, sourcePkg, subjectText);
    }

    private static String extractExtraText(CharSequence seq) {
        return TextUtils.isEmpty(seq) ? "" : seq.toString().trim();
    }

    private static String extractBodyText(Intent intent, String action) {
        CharSequence single = intent.getCharSequenceExtra(Intent.EXTRA_TEXT);
        if (!TextUtils.isEmpty(single)) {
            return single.toString().trim();
        }
        if (Intent.ACTION_SEND_MULTIPLE.equals(action)) {
            ArrayList<CharSequence> list = intent.getCharSequenceArrayListExtra(Intent.EXTRA_TEXT);
            if (list != null && !list.isEmpty()) {
                StringBuilder sb = new StringBuilder();
                for (CharSequence cs : list) {
                    if (!TextUtils.isEmpty(cs)) {
                        if (sb.length() > 0) {
                            sb.append("\n");
                        }
                        sb.append(cs.toString().trim());
                    }
                }
                return sb.toString().trim();
            }
        }
        return "";
    }

    private ArrayList<String> collectSharedImages(Intent intent, String action) {
        LinkedHashSet<Uri> uris = new LinkedHashSet<>();
        try {
            if (Intent.ACTION_SEND.equals(action)) {
                Object extra = intent.getParcelableExtra(Intent.EXTRA_STREAM);
                if (extra instanceof Uri) {
                    uris.add((Uri) extra);
                }
            } else if (Intent.ACTION_SEND_MULTIPLE.equals(action)) {
                ArrayList<Uri> streams = intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
                if (streams != null) {
                    for (Object item : streams) {
                        if (item instanceof Uri) {
                            uris.add((Uri) item);
                        }
                    }
                }
            }
        } catch (RuntimeException e) {
            Log.w(TAG, "failed to inspect share stream extras", e);
        }
        ClipData clip = intent.getClipData();
        if (clip != null) {
            for (int i = 0; i < clip.getItemCount(); i++) {
                Uri uri = clip.getItemAt(i).getUri();
                if (uri != null) {
                    uris.add(uri);
                }
            }
        }

        ArrayList<String> paths = new ArrayList<>();
        int idx = 0;
        for (Uri uri : uris) {
            if (paths.size() >= MAX_IMAGES) {
                break;
            }
            String copied = copySharedImage(uri, idx++);
            if (copied != null) {
                paths.add(copied);
            }
        }
        return paths;
    }

    private String copySharedImage(Uri uri, int index) {
        if (uri == null || !ContentResolver.SCHEME_CONTENT.equals(uri.getScheme())) {
            return null;
        }
        try {
            String authority = uri.getAuthority();
            if (authority != null) {
                ProviderInfo pi = getPackageManager().resolveContentProvider(authority, 0);
                if (pi != null && getPackageName().equals(pi.packageName)) {
                    Log.w(TAG, "ignoring self-provider share uri");
                    return null;
                }
            }
        } catch (RuntimeException ignored) {
        }

        String mime = getContentResolver().getType(uri);
        if (mime != null && !mime.startsWith("image/") && !"application/octet-stream".equals(mime)) {
            return null;
        }
        byte[] raw = readUriBytes(uri);
        if (raw == null || raw.length == 0) {
            return null;
        }

        String ext = extensionForMime(mime);
        if (raw.length > MAX_ATTACHMENT_BYTES) {
            byte[] compressed = compressToLimit(raw, MAX_ATTACHMENT_BYTES);
            if (compressed == null || compressed.length == 0) {
                return null;
            }
            raw = compressed;
            ext = ".jpg";
        }

        File dir = new File(getCacheDir(), "overlay_share");
        if (!dir.exists() && !dir.mkdirs()) {
            return null;
        }
        File outFile = new File(dir, "share_" + System.currentTimeMillis() + "_" + index + ext);
        try (FileOutputStream out = new FileOutputStream(outFile)) {
            out.write(raw);
            return outFile.getAbsolutePath();
        } catch (Exception e) {
            Log.w(TAG, "failed to store shared image", e);
            outFile.delete();
            return null;
        }
    }

    private byte[] readUriBytes(Uri uri) {
        try (InputStream in = getContentResolver().openInputStream(uri);
             ByteArrayOutputStream out = new ByteArrayOutputStream()) {
            if (in == null) {
                return null;
            }
            byte[] buf = new byte[16384];
            long total = 0;
            int n;
            while ((n = in.read(buf)) > 0) {
                total += n;
                if (total > MAX_RAW_READ_BYTES) {
                    return null;
                }
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        } catch (Exception e) {
            Log.w(TAG, "failed to read shared image uri", e);
            return null;
        }
    }

    private static byte[] compressToLimit(byte[] raw, int limitBytes) {
        try {
            BitmapFactory.Options bounds = new BitmapFactory.Options();
            bounds.inJustDecodeBounds = true;
            BitmapFactory.decodeByteArray(raw, 0, raw.length, bounds);
            int sample = 1;
            int maxDim = Math.max(bounds.outWidth, bounds.outHeight);
            while (maxDim / sample > 2400) {
                sample *= 2;
            }
            BitmapFactory.Options opts = new BitmapFactory.Options();
            opts.inSampleSize = sample;
            Bitmap bmp = BitmapFactory.decodeByteArray(raw, 0, raw.length, opts);
            if (bmp == null) {
                return null;
            }
            try {
                for (int q = 88; q >= 52; q -= 12) {
                    ByteArrayOutputStream bos = new ByteArrayOutputStream();
                    bmp.compress(Bitmap.CompressFormat.JPEG, q, bos);
                    byte[] candidate = bos.toByteArray();
                    if (candidate.length <= limitBytes) {
                        return candidate;
                    }
                }
                return null;
            } finally {
                bmp.recycle();
            }
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static String extensionForMime(String mime) {
        if (mime != null) {
            if (mime.contains("jpeg") || mime.contains("jpg")) {
                return ".jpg";
            }
            if (mime.contains("webp")) {
                return ".webp";
            }
            if (mime.contains("gif")) {
                return ".gif";
            }
        }
        return ".png";
    }
}
