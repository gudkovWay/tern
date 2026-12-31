package so.stencil.platform;

import android.app.Notification;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Person;
import android.app.RemoteInput;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Parcelable;
import android.service.notification.NotificationListenerService;
import android.service.notification.StatusBarNotification;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashSet;
import java.util.Iterator;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Opt-in RAM-only notification listener for AyuGram / Telegram notifications and
 * strictly filtered Ozon / Yandex Go delivery alerts.
 *
 * Runs in the main process (no android:process) so JNI reads static RAM directly.
 * Keeps the class name TelegramNoticeService so AndroidManifest.xml and already-granted
 * enabled_notification_listeners never break. Never writes notification text to disk
 * and never logs message contents.
 */
public final class TelegramNoticeService extends NotificationListenerService {
    static final int MAX_NOTICES = 24;
    static final int MAX_MESSAGES = 8;
    static final int MAX_CHAT_CHARS = 64;
    static final int MAX_SENDER_CHARS = 48;
    static final int MAX_PREVIEW_CHARS = 160;
    static final String APP_AYUGRAM = "ayugram";
    static final String APP_OZON = "ozon";
    static final String APP_YANDEX = "yandex";

    private static final int ID_HEX_CHARS = 16;
    private static final String SELF_PACKAGE = "so.stencil.tern";
    private static final String OZON_PACKAGE = "ru.ozon.app.android";
    private static final String YANDEX_PACKAGE = "ru.yandex.taxi";
    private static final String DRAFT_CLIP_LABEL = "Tern G2 Draft";

    private static final Set<String> AYUGRAM_PACKAGES = Collections.unmodifiableSet(
            new HashSet<String>(Arrays.asList(
                    "com.radolyn.ayugram"
            )));

    private static final String[] PROMO_DENY_SUBSTRINGS = {
            "скидк", "акци", "кэшбэк", "кэшбек", "кешбэк", "кешбек",
            "балл", "распродаж", "выгод", "промокод", "подборк", "снизил",
            "реклам", "розыгрыш", "бонус", "дарим",
            "promo", "marketing", "sale", "recommend", "digest", "news", "offer"
    };

    private static final String[] DELIVERY_ALLOW_SUBSTRINGS = {
            "курьер", "доставк", "приедет", "у двери", "подъезд", "в пути",
            "прибыл", "выдан", "заказ", "получит", "пвз", "пункт выдач",
            "передан", "рядом", "ожидает", "подача", "водитель", "машин",
            "delivery", "courier", "order", "driver", "arriving", "pickup"
    };

    private static final String[] LIVE_TRACKING_SUBSTRINGS = {
            "курьер", "в пути", "приедет", "прибыл", "у двери", "подъезд",
            "передан курьеру", "рядом", "ожидает", "подача",
            "courier", "arriving"
    };

    private static final Set<String> GENERIC_DELIVERY_TITLES = Collections.unmodifiableSet(
            new HashSet<String>(Arrays.asList(
                    "ozon", "yandex", "yandex go", "яндекс", "яндекс go",
                    "яндекс еда", "яндекс лавка", "яндекс такси"
            )));

    static final class NoticeMessage {
        final String sender;
        final String text;
        final long timeMs;

        NoticeMessage(String sender, String text, long timeMs) {
            this.sender = sender;
            this.text = text;
            this.timeMs = timeMs;
        }
    }

    interface DeliveryMirrorSink {
        boolean post(
                Context context,
                String noticeId,
                String title,
                String body,
                PendingIntent contentIntent);

        void cancel(Context context, String noticeId);
    }

    private static final DeliveryMirrorSink DEFAULT_MIRROR_SINK = new DeliveryMirrorSink() {
        @Override
        public boolean post(
                Context context,
                String noticeId,
                String title,
                String body,
                PendingIntent contentIntent) {
            return StencilNotifications.postDeliveryMirror(
                    context, noticeId, title, body, contentIntent);
        }

        @Override
        public void cancel(Context context, String noticeId) {
            StencilNotifications.cancelDeliveryMirror(context, noticeId);
        }
    };

    private static final class ReplyAction {
        final PendingIntent intent;
        final RemoteInput remoteInput;

        ReplyAction(PendingIntent intent, RemoteInput remoteInput) {
            this.intent = intent;
            this.remoteInput = remoteInput;
        }
    }

    private static final class Notice {
        final String key;
        final String id;
        final String app;
        final String chat;
        final String sender;
        final String preview;
        final long timeMs;
        final List<NoticeMessage> messages;
        final boolean canReply;
        final PendingIntent replyIntent;
        final RemoteInput replyInput;
        final PendingIntent contentIntent;

        Notice(
                String key,
                String id,
                String app,
                String chat,
                String sender,
                String preview,
                long timeMs,
                List<NoticeMessage> messages,
                boolean canReply,
                PendingIntent replyIntent,
                RemoteInput replyInput,
                PendingIntent contentIntent) {
            this.key = key;
            this.id = id;
            this.app = app;
            this.chat = chat;
            this.sender = sender;
            this.preview = preview;
            this.timeMs = timeMs;
            this.messages = messages;
            this.canReply = canReply;
            this.replyIntent = replyIntent;
            this.replyInput = replyInput;
            this.contentIntent = contentIntent;
        }
    }

    private static final ArrayList<Notice> NOTICES = new ArrayList<Notice>(MAX_NOTICES);
    private static final Set<String> MIRRORED_DELIVERY_IDS = new HashSet<String>();
    private static volatile DeliveryMirrorSink mirrorSink = DEFAULT_MIRROR_SINK;
    private static volatile boolean active;
    private static final AtomicLong EPOCH = new AtomicLong(0);
    private static final String RELAY_CONFIG_NAME = "g2-widget-relay.json";
    private static final ScheduledExecutorService RELAY_EXEC =
            Executors.newSingleThreadScheduledExecutor();
    private static ScheduledFuture<?> pendingRelayPush;

    static void setDeliveryMirrorSinkForTest(DeliveryMirrorSink sink) {
        mirrorSink = sink == null ? DEFAULT_MIRROR_SINK : sink;
    }

    static void setActive(boolean on) {
        active = on;
        if (!on) {
            clear();
        }
    }

    static boolean isActive() {
        return active;
    }

    static long epoch() {
        return EPOCH.get();
    }

    static String appForPackage(String packageName) {
        if (packageName == null || packageName.isEmpty() || SELF_PACKAGE.equals(packageName)) {
            return null;
        }
        if (AYUGRAM_PACKAGES.contains(packageName)) {
            return APP_AYUGRAM;
        }
        if (OZON_PACKAGE.equals(packageName)) {
            return APP_OZON;
        }
        if (YANDEX_PACKAGE.equals(packageName)) {
            return APP_YANDEX;
        }
        return null;
    }

    static boolean isAllowedPackage(String packageName) {
        return appForPackage(packageName) != null;
    }

    static boolean isDeliveryApp(String app) {
        return APP_OZON.equals(app) || APP_YANDEX.equals(app);
    }

    static boolean isIgnoredFlags(int flags) {
        return (flags & (Notification.FLAG_GROUP_SUMMARY | Notification.FLAG_ONGOING_EVENT)) != 0;
    }

    static boolean isIgnoredFlagsForApp(String app, int flags) {
        if (isDeliveryApp(app)) {
            // Live courier / ride tracking notifications may use FLAG_ONGOING_EVENT;
            // still drop group summary aggregates.
            return (flags & Notification.FLAG_GROUP_SUMMARY) != 0;
        }
        return isIgnoredFlags(flags);
    }

    private static String normalizeFilterText(String text) {
        if (text == null || text.isEmpty()) return "";
        return text.toLowerCase(Locale.ROOT).replace('\u0451', '\u0435');
    }

    private static boolean containsAnySubstring(String haystack, String[] needles) {
        for (String needle : needles) {
            if (haystack.contains(needle)) {
                return true;
            }
        }
        return false;
    }

    private static boolean containsAsciiWord(String haystack, String word) {
        int len = haystack.length();
        int wlen = word.length();
        int idx = haystack.indexOf(word);
        while (idx >= 0) {
            boolean leftOk = idx == 0 || !isAsciiLetter(haystack.charAt(idx - 1));
            int after = idx + wlen;
            boolean rightOk = after >= len || !isAsciiLetter(haystack.charAt(after));
            if (leftOk && rightOk) {
                return true;
            }
            idx = haystack.indexOf(word, idx + 1);
        }
        return false;
    }

    private static boolean isAsciiLetter(char c) {
        return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z');
    }

    private static boolean containsWordPrefix(String haystack, String prefix) {
        int idx = haystack.indexOf(prefix);
        while (idx >= 0) {
            if (idx == 0 || !Character.isLetter(haystack.charAt(idx - 1))) {
                return true;
            }
            idx = haystack.indexOf(prefix, idx + 1);
        }
        return false;
    }

    private static boolean containsPromoSignal(String normalized) {
        return containsAnySubstring(normalized, PROMO_DENY_SUBSTRINGS)
                || containsAsciiWord(normalized, "ads");
    }

    private static boolean containsDeliverySignal(String normalized) {
        return containsAnySubstring(normalized, DELIVERY_ALLOW_SUBSTRINGS)
                || containsWordPrefix(normalized, "лавк");
    }

    private static boolean containsLiveTrackingSignal(String normalized) {
        return containsAnySubstring(normalized, LIVE_TRACKING_SUBSTRINGS);
    }

    /**
     * Strict deterministic delivery/courier filter for Ozon and Yandex Go.
     * Hard-rejects promos, ads, cashback, and marketing campaigns; when both promo and
     * delivery wording appear, promo denylist wins unless an explicit live-tracking signal
     * is present (and the channel itself is not a promo/marketing channel).
     */
    static boolean isDeliveryNotification(
            String app, String channelId, String title, String text) {
        if (!isDeliveryApp(app)) {
            return false;
        }
        String normChannel = normalizeFilterText(channelId);
        String normTitle = normalizeFilterText(title);
        String normText = normalizeFilterText(text);
        if (normChannel.isEmpty() && normTitle.isEmpty() && normText.isEmpty()) {
            return false;
        }
        if (!normChannel.isEmpty() && containsPromoSignal(normChannel)) {
            return false;
        }
        String combined = normChannel + "\n" + normTitle + "\n" + normText;
        if (!containsDeliverySignal(combined)) {
            return false;
        }
        if (containsPromoSignal(combined)) {
            return containsLiveTrackingSignal(combined);
        }
        return true;
    }

    static String deliveryMirrorTitle(String app) {
        if (APP_OZON.equals(app)) {
            return "Ozon · Доставка";
        }
        if (APP_YANDEX.equals(app)) {
            return "Yandex Go · Курьер";
        }
        return "";
    }

    static String deliveryMirrorBody(String sender, String preview) {
        String cleanSender = clamp(sender, MAX_SENDER_CHARS);
        String cleanPreview = clamp(preview, MAX_PREVIEW_CHARS);
        if (cleanPreview.isEmpty()) {
            return cleanSender;
        }
        if (cleanSender.isEmpty()) {
            return cleanPreview;
        }
        String lowerSender = cleanSender.toLowerCase(Locale.ROOT);
        if (GENERIC_DELIVERY_TITLES.contains(lowerSender)
                || cleanPreview.toLowerCase(Locale.ROOT).startsWith(lowerSender)) {
            return cleanPreview;
        }
        return clamp(cleanSender + " — " + cleanPreview, MAX_PREVIEW_CHARS);
    }

    private static boolean isUnsupportedG2Glyph(char c) {
        return Character.isSurrogate(c)
                || (c >= 0x2600 && c <= 0x27BF)
                || (c >= 0xFE00 && c <= 0xFE0F)
                || c == 0x200D
                || c == 0x20E3
                || c == 0xFEFF;
    }

    static String clamp(String text, int maxChars) {
        if (text == null || text.isEmpty() || maxChars <= 0) return "";
        StringBuilder sb = new StringBuilder(Math.min(text.length(), maxChars));
        boolean lastSpace = false;
        for (int i = 0; i < text.length(); i++) {
            char c = text.charAt(i);
            if (isUnsupportedG2Glyph(c) || Character.isWhitespace(c) || c < 0x20) {
                if (sb.length() > 0 && !lastSpace) {
                    if (sb.length() >= maxChars) break;
                    sb.append(' ');
                    lastSpace = true;
                }
            } else {
                if (sb.length() >= maxChars) break;
                sb.append(c);
                lastSpace = false;
            }
        }
        int end = sb.length();
        while (end > 0 && sb.charAt(end - 1) == ' ') {
            end--;
        }
        return sb.substring(0, end);
    }

    static String sha256HexPrefix(String key) {
        if (key == null) return "";
        try {
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            byte[] digest = md.digest(key.getBytes(StandardCharsets.UTF_8));
            char[] hex = new char[ID_HEX_CHARS];
            final char[] digits = "0123456789abcdef".toCharArray();
            for (int i = 0; i < ID_HEX_CHARS / 2; i++) {
                int v = digest[i] & 0xFF;
                hex[i * 2] = digits[v >>> 4];
                hex[i * 2 + 1] = digits[v & 0x0F];
            }
            return new String(hex);
        } catch (NoSuchAlgorithmException impossible) {
            return Integer.toHexString(key.hashCode());
        }
    }

    static boolean isEnabledInSetting(String enabledListeners, String packageName) {
        if (enabledListeners == null || enabledListeners.isEmpty()
                || packageName == null || packageName.isEmpty()) {
            return false;
        }
        String fullName = packageName + "/" + TelegramNoticeService.class.getName();
        String shortName = packageName + "/." + TelegramNoticeService.class.getSimpleName();
        String[] entries = enabledListeners.split(":");
        for (String entry : entries) {
            String trimmed = entry.trim();
            if (fullName.equals(trimmed) || shortName.equals(trimmed)) {
                return true;
            }
        }
        return false;
    }

    static List<NoticeMessage> normalizeMessages(
            List<NoticeMessage> rawMessages,
            String fallbackSender,
            String fallbackPreview,
            long fallbackTimeMs) {
        String clampedFallbackSender = clamp(fallbackSender, MAX_SENDER_CHARS);
        String clampedFallbackPreview = clamp(fallbackPreview, MAX_PREVIEW_CHARS);
        ArrayList<NoticeMessage> cleaned = new ArrayList<NoticeMessage>();
        if (rawMessages != null) {
            for (NoticeMessage m : rawMessages) {
                if (m == null) continue;
                String s = clamp(m.sender, MAX_SENDER_CHARS);
                String t = clamp(m.text, MAX_PREVIEW_CHARS);
                if (s.isEmpty() && t.isEmpty()) continue;
                if (s.isEmpty()) s = clampedFallbackSender;
                long ts = m.timeMs > 0 ? m.timeMs : fallbackTimeMs;
                cleaned.add(new NoticeMessage(s, t, ts));
            }
        }
        if (cleaned.isEmpty() && (!clampedFallbackSender.isEmpty() || !clampedFallbackPreview.isEmpty())) {
            cleaned.add(new NoticeMessage(
                    clampedFallbackSender, clampedFallbackPreview, fallbackTimeMs));
        }
        if (cleaned.size() > MAX_MESSAGES) {
            cleaned = new ArrayList<NoticeMessage>(
                    cleaned.subList(cleaned.size() - MAX_MESSAGES, cleaned.size()));
        }
        return Collections.unmodifiableList(cleaned);
    }

    static boolean recordNotice(String key, String rawSender, String rawPreview, long timeMs) {
        return recordNotice(
                key, APP_AYUGRAM, rawSender, rawSender, rawPreview, timeMs, null,
                false, null, null, null);
    }

    static boolean recordNotice(
            String key,
            String app,
            String rawChat,
            String rawSender,
            String rawPreview,
            long timeMs,
            List<NoticeMessage> rawMessages,
            boolean canReply) {
        return recordNotice(
                key, app, rawChat, rawSender, rawPreview, timeMs, rawMessages,
                canReply, null, null, null);
    }

    private static boolean recordNotice(
            String key,
            String app,
            String rawChat,
            String rawSender,
            String rawPreview,
            long timeMs,
            List<NoticeMessage> rawMessages,
            boolean canReply,
            PendingIntent replyIntent,
            RemoteInput replyInput,
            PendingIntent contentIntent) {
        if (!active || key == null || key.isEmpty()) return false;
        String resolvedApp = (app == null || app.isEmpty()) ? APP_AYUGRAM : app;
        String sender = clamp(rawSender, MAX_SENDER_CHARS);
        String chat = clamp(rawChat, MAX_CHAT_CHARS);
        String preview = clamp(rawPreview, MAX_PREVIEW_CHARS);
        List<NoticeMessage> messages = normalizeMessages(rawMessages, sender, preview, timeMs);
        if (preview.isEmpty() && !messages.isEmpty()) {
            preview = messages.get(messages.size() - 1).text;
        }
        if (sender.isEmpty() && !messages.isEmpty()) {
            sender = messages.get(messages.size() - 1).sender;
        }
        if (chat.isEmpty()) {
            chat = sender;
        }
        if (chat.isEmpty() && (!preview.isEmpty()
                || (rawChat != null && !rawChat.trim().isEmpty())
                || (rawSender != null && !rawSender.trim().isEmpty()))) {
            chat = isDeliveryApp(resolvedApp) ? "Доставка" : "Чат";
            if (sender.isEmpty()) {
                sender = chat;
            }
        }
        if (sender.isEmpty() && preview.isEmpty() && chat.isEmpty()) return false;

        String id = sha256HexPrefix(key);
        boolean effectiveCanReply = canReply || (replyIntent != null && replyInput != null);
        Notice entry = new Notice(
                key, id, resolvedApp, chat, sender, preview, timeMs, messages,
                effectiveCanReply, replyIntent, replyInput, contentIntent);
        synchronized (NOTICES) {
            if (!active) return false;
            Iterator<Notice> it = NOTICES.iterator();
            while (it.hasNext()) {
                if (key.equals(it.next().key)) {
                    it.remove();
                    break;
                }
            }
            int insertAt = 0;
            while (insertAt < NOTICES.size() && NOTICES.get(insertAt).timeMs > timeMs) {
                insertAt++;
            }
            NOTICES.add(insertAt, entry);
            while (NOTICES.size() > MAX_NOTICES) {
                NOTICES.remove(NOTICES.size() - 1);
            }
            EPOCH.incrementAndGet();
        }
        return true;
    }

    static boolean removeNotice(String key) {
        if (key == null || key.isEmpty()) return false;
        synchronized (NOTICES) {
            Iterator<Notice> it = NOTICES.iterator();
            while (it.hasNext()) {
                if (key.equals(it.next().key)) {
                    it.remove();
                    EPOCH.incrementAndGet();
                    return true;
                }
            }
        }
        return false;
    }

    static void clear() {
        boolean hadEntries;
        synchronized (NOTICES) {
            hadEntries = !NOTICES.isEmpty();
            NOTICES.clear();
            MIRRORED_DELIVERY_IDS.clear();
            EPOCH.incrementAndGet();
        }
        if (hadEntries) {
            StencilActivity.wakeCarlyCall();
        }
    }

    private static void cancelAllDeliveryMirrors(Context context) {
        List<String> ids;
        synchronized (NOTICES) {
            if (MIRRORED_DELIVERY_IDS.isEmpty()) return;
            ids = new ArrayList<String>(MIRRORED_DELIVERY_IDS);
            MIRRORED_DELIVERY_IDS.clear();
        }
        DeliveryMirrorSink sink = mirrorSink;
        for (String id : ids) {
            try {
                sink.cancel(context, id);
            } catch (RuntimeException ignored) {
            }
        }
    }

    static boolean handlePosted(
            Context context,
            String packageName,
            String key,
            int flags,
            String channelId,
            String conversationTitle,
            String title,
            String preview,
            long timeMs,
            List<NoticeMessage> rawMessages,
            PendingIntent replyIntent,
            RemoteInput replyInput,
            PendingIntent contentIntent) {
        if (!active || key == null || key.isEmpty()) return false;
        String app = appForPackage(packageName);
        if (app == null || isIgnoredFlagsForApp(app, flags)) return false;

        if (isDeliveryApp(app)) {
            if (!isDeliveryNotification(app, channelId, title, preview)) {
                return false;
            }
        }

        String chat = (conversationTitle != null && !conversationTitle.trim().isEmpty())
                ? conversationTitle
                : title;
        String sender = (title != null && !title.trim().isEmpty()) ? title : chat;
        if (conversationTitle != null && !conversationTitle.trim().isEmpty()
                && (title == null || title.trim().isEmpty()
                        || title.trim().equals(conversationTitle.trim()))
                && rawMessages != null && !rawMessages.isEmpty()) {
            NoticeMessage newest = rawMessages.get(rawMessages.size() - 1);
            if (newest != null && newest.sender != null && !newest.sender.trim().isEmpty()) {
                sender = newest.sender;
            }
        }
        boolean canReply = replyIntent != null && replyInput != null;
        boolean recorded = recordNotice(
                key, app, chat, sender, preview, timeMs, rawMessages,
                canReply, replyIntent, replyInput, contentIntent);
        if (recorded && isDeliveryApp(app)) {
            String noticeId = sha256HexPrefix(key);
            String mirrorTitle = deliveryMirrorTitle(app);
            String mirrorBody = deliveryMirrorBody(sender, preview);
            try {
                if (mirrorSink.post(context, noticeId, mirrorTitle, mirrorBody, contentIntent)) {
                    synchronized (NOTICES) {
                        MIRRORED_DELIVERY_IDS.add(noticeId);
                    }
                }
            } catch (RuntimeException ignored) {
            }
        }
        return recorded;
    }

    static boolean handleRemoved(Context context, String packageName, String key) {
        if (key == null || key.isEmpty()) return false;
        String app = appForPackage(packageName);
        if (app == null) return false;
        if (isDeliveryApp(app)) {
            String noticeId = sha256HexPrefix(key);
            synchronized (NOTICES) {
                MIRRORED_DELIVERY_IDS.remove(noticeId);
            }
            try {
                mirrorSink.cancel(context, noticeId);
            } catch (RuntimeException ignored) {
            }
        }
        if (!active) return false;
        return removeNotice(key);
    }

    static boolean hasCachedIntentsForTest(String noticeId) {
        if (noticeId == null || noticeId.isEmpty()) return false;
        synchronized (NOTICES) {
            for (Notice n : NOTICES) {
                if (noticeId.equals(n.id)) {
                    return n.replyIntent != null || n.replyInput != null || n.contentIntent != null;
                }
            }
        }
        return false;
    }

    /**
     * Sends a direct reply through Android's cached RemoteInput PendingIntent for {@code noticeId}.
     * Returns false if the notice is missing, non-replyable, expired, or canceled.
     */
    static boolean replyToNotice(Context ctx, String noticeId, String text) {
        if (ctx == null || noticeId == null || noticeId.isEmpty()
                || text == null || text.trim().isEmpty()) {
            return false;
        }
        PendingIntent replyIntent = null;
        RemoteInput replyInput = null;
        synchronized (NOTICES) {
            for (Notice n : NOTICES) {
                if (noticeId.equals(n.id)) {
                    replyIntent = n.replyIntent;
                    replyInput = n.replyInput;
                    break;
                }
            }
        }
        if (replyIntent == null || replyInput == null) {
            return false;
        }
        try {
            Intent fillIn = new Intent();
            Bundle results = new Bundle();
            results.putCharSequence(replyInput.getResultKey(), text);
            RemoteInput.addResultsToIntent(new RemoteInput[] {replyInput}, fillIn, results);
            replyIntent.send(ctx, 0, fillIn);
            return true;
        } catch (PendingIntent.CanceledException | RuntimeException ignored) {
            return false;
        }
    }

    private static boolean copyDraftToClipboard(Context ctx, String text) {
        try {
            Looper main = Looper.getMainLooper();
            if (main == null || Looper.myLooper() == main) {
                ClipboardManager cm = ctx.getSystemService(ClipboardManager.class);
                if (cm == null) return false;
                cm.setPrimaryClip(ClipData.newPlainText(DRAFT_CLIP_LABEL, text));
                return true;
            }
            final boolean[] ok = new boolean[1];
            final CountDownLatch latch = new CountDownLatch(1);
            new Handler(main).post(new Runnable() {
                @Override
                public void run() {
                    try {
                        ClipboardManager cm = ctx.getSystemService(ClipboardManager.class);
                        if (cm != null) {
                            cm.setPrimaryClip(ClipData.newPlainText(DRAFT_CLIP_LABEL, text));
                            ok[0] = true;
                        }
                    } catch (RuntimeException ignored) {
                    } finally {
                        latch.countDown();
                    }
                }
            });
            latch.await(1500L, TimeUnit.MILLISECONDS);
            return ok[0];
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return false;
        } catch (RuntimeException ignored) {
            return false;
        }
    }

    /**
     * Local fallback for saving a voice draft: copies {@code text} to ClipboardManager
     * ("Tern G2 Draft") and launches the cached chat contentIntent if still available.
     * Returns true if clipboard copy succeeded.
     */
    static boolean openDraft(Context ctx, String noticeId, String text) {
        if (ctx == null || text == null || text.trim().isEmpty()) {
            return false;
        }
        boolean copied = copyDraftToClipboard(ctx, text);
        PendingIntent contentIntent = null;
        if (noticeId != null && !noticeId.isEmpty()) {
            synchronized (NOTICES) {
                for (Notice n : NOTICES) {
                    if (noticeId.equals(n.id)) {
                        contentIntent = n.contentIntent;
                        break;
                    }
                }
            }
        }
        if (contentIntent != null) {
            try {
                contentIntent.send();
            } catch (PendingIntent.CanceledException | RuntimeException ignored) {
            }
        }
        return copied;
    }

    static String noticesJson() {
        StringBuilder sb = new StringBuilder();
        sb.append('[');
        synchronized (NOTICES) {
            boolean first = true;
            for (Notice n : NOTICES) {
                if (!first) sb.append(',');
                first = false;
                int count = Math.max(1, n.messages.size());
                sb.append("{\"id\":").append(CarlyCallAudio.quoteJson(n.id))
                        .append(",\"app\":").append(CarlyCallAudio.quoteJson(n.app))
                        .append(",\"chat\":").append(CarlyCallAudio.quoteJson(n.chat))
                        .append(",\"sender\":").append(CarlyCallAudio.quoteJson(n.sender))
                        .append(",\"preview\":").append(CarlyCallAudio.quoteJson(n.preview))
                        .append(",\"timeMs\":").append(n.timeMs)
                        .append(",\"count\":").append(count)
                        .append(",\"canReply\":").append(n.canReply)
                        .append(",\"messages\":[");
                for (int i = 0; i < n.messages.size(); i++) {
                    if (i > 0) sb.append(',');
                    NoticeMessage m = n.messages.get(i);
                    sb.append("{\"sender\":").append(CarlyCallAudio.quoteJson(m.sender))
                            .append(",\"text\":").append(CarlyCallAudio.quoteJson(m.text))
                            .append(",\"timeMs\":").append(m.timeMs)
                            .append('}');
                }
                sb.append("]}");
            }
        }
        sb.append(']');
        return sb.toString();
    }

    private static String extractExtra(Bundle extras, String key) {
        if (extras == null) return "";
        CharSequence cs = extras.getCharSequence(key);
        return cs == null ? "" : cs.toString();
    }

    private static List<NoticeMessage> extractMessagingStyleMessages(
            Bundle extras, String fallbackSender, String fallbackPreview, long fallbackTimeMs) {
        ArrayList<NoticeMessage> parsed = null;
        if (extras != null) {
            Parcelable[] raw = extras.getParcelableArray(Notification.EXTRA_MESSAGES);
            if (raw != null && raw.length > 0) {
                parsed = new ArrayList<NoticeMessage>(raw.length);
                for (Parcelable item : raw) {
                    if (!(item instanceof Bundle)) continue;
                    Bundle mb = (Bundle) item;
                    CharSequence textCs = mb.getCharSequence("text");
                    String msgText = textCs == null ? "" : textCs.toString();
                    String msgSender = "";
                    if (Build.VERSION.SDK_INT >= 28) {
                        Parcelable personObj = mb.getParcelable("sender_person");
                        if (personObj instanceof Person) {
                            CharSequence nameCs = ((Person) personObj).getName();
                            if (nameCs != null) {
                                msgSender = nameCs.toString();
                            }
                        }
                    }
                    if (msgSender.isEmpty()) {
                        CharSequence senderCs = mb.getCharSequence("sender");
                        if (senderCs != null) {
                            msgSender = senderCs.toString();
                        }
                    }
                    long msgTime = mb.getLong("time", fallbackTimeMs);
                    parsed.add(new NoticeMessage(msgSender, msgText, msgTime));
                }
            }
        }
        return normalizeMessages(parsed, fallbackSender, fallbackPreview, fallbackTimeMs);
    }

    private static ReplyAction extractReplyAction(Notification notification) {
        if (notification == null || notification.actions == null) return null;
        for (Notification.Action action : notification.actions) {
            if (action == null || action.actionIntent == null) continue;
            RemoteInput[] inputs = action.getRemoteInputs();
            if (inputs == null || inputs.length == 0) continue;
            for (RemoteInput input : inputs) {
                if (input != null && input.getResultKey() != null && !input.getResultKey().isEmpty()) {
                    return new ReplyAction(action.actionIntent, input);
                }
            }
        }
        return null;
    }

    private boolean isMutedByRanking(StatusBarNotification sbn, String app) {
        if (!APP_AYUGRAM.equals(app)) return false;
        try {
            RankingMap map = getCurrentRanking();
            if (map == null) return false;
            Ranking ranking = new Ranking();
            if (!map.getRanking(sbn.getKey(), ranking)) return false;
            int imp = ranking.getImportance();
            if (imp != NotificationManager.IMPORTANCE_UNSPECIFIED
                    && imp <= NotificationManager.IMPORTANCE_LOW) {
                return true;
            }
            if (Build.VERSION.SDK_INT >= 28 && ranking.isSuspended()) {
                return true;
            }
        } catch (RuntimeException ignored) {
        }
        return false;
    }

    private boolean acceptPosted(StatusBarNotification sbn) {
        String pkg = sbn.getPackageName();
        if (pkg == null || pkg.equals(getPackageName())) return false;
        String app = appForPackage(pkg);
        if (app == null) return false;
        if (isMutedByRanking(sbn, app)) return false;
        Notification notification = sbn.getNotification();
        if (notification == null) return false;
        Bundle extras = notification.extras;
        String conversationTitle = extractExtra(extras, Notification.EXTRA_CONVERSATION_TITLE);
        String title = extractExtra(extras, Notification.EXTRA_TITLE);
        String preview = extractExtra(extras, Notification.EXTRA_BIG_TEXT);
        if (preview.isEmpty()) {
            preview = extractExtra(extras, Notification.EXTRA_TEXT);
        }
        if (preview.isEmpty()) {
            preview = extractExtra(extras, Notification.EXTRA_SUMMARY_TEXT);
        }
        String fallbackSender = title.isEmpty() ? conversationTitle : title;
        List<NoticeMessage> messages = extractMessagingStyleMessages(
                extras, fallbackSender, preview, sbn.getPostTime());
        if (preview.isEmpty() && !messages.isEmpty()) {
            preview = messages.get(messages.size() - 1).text;
        }
        String channelId = notification.getChannelId();
        ReplyAction reply = extractReplyAction(notification);
        return handlePosted(
                this,
                pkg,
                sbn.getKey(),
                notification.flags,
                channelId,
                conversationTitle,
                title,
                preview,
                sbn.getPostTime(),
                messages,
                reply != null ? reply.intent : null,
                reply != null ? reply.remoteInput : null,
                notification.contentIntent);
    }

    private static String extractJsonString(String json, String key) {
        if (json == null || key == null) return "";
        String needle = "\"" + key + "\"";
        int idx = json.indexOf(needle);
        if (idx < 0) return "";
        int colon = json.indexOf(':', idx + needle.length());
        if (colon < 0) return "";
        int start = json.indexOf('"', colon + 1);
        if (start < 0) return "";
        StringBuilder out = new StringBuilder();
        for (int i = start + 1; i < json.length(); i++) {
            char c = json.charAt(i);
            if (c == '\\' && i + 1 < json.length()) {
                out.append(json.charAt(++i));
            } else if (c == '"') {
                return out.toString();
            } else {
                out.append(c);
            }
        }
        return "";
    }

    private static void pushNoticesToRelayNow(Context context) {
        if (context == null) return;
        File dir = context.getExternalFilesDir(null);
        if (dir == null) return;
        File cfg = new File(dir, RELAY_CONFIG_NAME);
        if (!cfg.isFile() || cfg.length() <= 0 || cfg.length() > 4096) return;
        String raw;
        try (FileInputStream fis = new FileInputStream(cfg)) {
            ByteArrayOutputStream bos = new ByteArrayOutputStream();
            byte[] buf = new byte[1024];
            int n;
            while ((n = fis.read(buf)) > 0) {
                bos.write(buf, 0, n);
            }
            raw = new String(bos.toByteArray(), StandardCharsets.UTF_8);
        } catch (Exception ignored) {
            return;
        }
        String urlStr = extractJsonString(raw, "url");
        String token = extractJsonString(raw, "token");
        if (!urlStr.startsWith("https://") || token.isEmpty()) return;

        byte[] payload = noticesJson().getBytes(StandardCharsets.UTF_8);
        HttpURLConnection conn = null;
        try {
            conn = (HttpURLConnection) new URL(urlStr).openConnection();
            conn.setRequestMethod("POST");
            conn.setConnectTimeout(4000);
            conn.setReadTimeout(4000);
            conn.setDoOutput(true);
            conn.setRequestProperty("Content-Type", "application/json; charset=utf-8");
            conn.setRequestProperty("Authorization", "Bearer " + token);
            try (OutputStream os = conn.getOutputStream()) {
                os.write(payload);
            }
            conn.getResponseCode();
        } catch (Exception ignored) {
        } finally {
            if (conn != null) conn.disconnect();
        }
    }

    private static void scheduleWidgetRelayPush(final Context context) {
        if (context == null) return;
        final Context appCtx = context.getApplicationContext();
        synchronized (RELAY_EXEC) {
            if (pendingRelayPush != null) {
                pendingRelayPush.cancel(false);
            }
            pendingRelayPush = RELAY_EXEC.schedule(new Runnable() {
                @Override
                public void run() {
                    pushNoticesToRelayNow(appCtx);
                }
            }, 900, TimeUnit.MILLISECONDS);
        }
    }

    @Override
    public void onListenerConnected() {
        if (!active) return;
        super.onListenerConnected();
        clear();
        boolean changed = false;
        try {
            StatusBarNotification[] current = getActiveNotifications();
            if (current != null && current.length > 0) {
                Arrays.sort(current, new Comparator<StatusBarNotification>() {
                    @Override
                    public int compare(StatusBarNotification a, StatusBarNotification b) {
                        return Long.compare(a.getPostTime(), b.getPostTime());
                    }
                });
                for (StatusBarNotification sbn : current) {
                    if (sbn != null && isAllowedPackage(sbn.getPackageName())) {
                        if (acceptPosted(sbn)) changed = true;
                    }
                }
            }
        } catch (RuntimeException ignored) {
        }
        scheduleWidgetRelayPush(this);
        if (changed) {
            StencilActivity.wakeCarlyCall();
        }
    }

    @Override
    public void onNotificationPosted(StatusBarNotification sbn) {
        if (!active || sbn == null) return;
        String pkg = sbn.getPackageName();
        if (pkg == null || pkg.equals(getPackageName()) || !isAllowedPackage(pkg)) return;
        if (acceptPosted(sbn)) {
            scheduleWidgetRelayPush(this);
            StencilActivity.wakeCarlyCall();
        } else if (handleRemoved(this, pkg, sbn.getKey())) {
            scheduleWidgetRelayPush(this);
            StencilActivity.wakeCarlyCall();
        }
    }

    @Override
    public void onNotificationRemoved(StatusBarNotification sbn) {
        if (sbn == null) return;
        String pkg = sbn.getPackageName();
        if (pkg == null || pkg.equals(getPackageName()) || !isAllowedPackage(pkg)) return;
        if (handleRemoved(this, pkg, sbn.getKey())) {
            scheduleWidgetRelayPush(this);
            StencilActivity.wakeCarlyCall();
        }
    }

    @Override
    public void onListenerDisconnected() {
        cancelAllDeliveryMirrors(this);
        clear();
        super.onListenerDisconnected();
    }
}
