package so.stencil.platform;

import android.app.Notification;
import android.os.Bundle;
import android.service.notification.NotificationListenerService;
import android.service.notification.StatusBarNotification;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.ArrayDeque;
import java.util.Arrays;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashSet;
import java.util.Iterator;
import java.util.Set;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Opt-in RAM-only notification listener for AyuGram / Telegram notifications.
 *
 * Runs in the main process (no android:process) so JNI reads static RAM directly.
 * Strictly ignores all packages outside the Telegram/AyuGram allowlist, never writes
 * to disk, and never logs message content.
 */
public final class TelegramNoticeService extends NotificationListenerService {
    static final int MAX_NOTICES = 12;
    static final int MAX_SENDER_CHARS = 48;
    static final int MAX_PREVIEW_CHARS = 160;
    private static final int ID_HEX_CHARS = 16;

    private static final Set<String> ALLOWED_PACKAGES = Collections.unmodifiableSet(
            new HashSet<String>(Arrays.asList(
                    "com.radolyn.ayugram",
                    "org.telegram.messenger",
                    "org.telegram.messenger.web",
                    "org.telegram.plus",
                    "tw.nekomimi.nekogram"
            )));

    private static final class Notice {
        final String key;
        final String id;
        final String sender;
        final String preview;
        final long timeMs;

        Notice(String key, String id, String sender, String preview, long timeMs) {
            this.key = key;
            this.id = id;
            this.sender = sender;
            this.preview = preview;
            this.timeMs = timeMs;
        }
    }

    private static final ArrayDeque<Notice> NOTICES = new ArrayDeque<Notice>(MAX_NOTICES);
    private static volatile boolean active;
    private static final AtomicLong EPOCH = new AtomicLong(0);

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

    static boolean isAllowedPackage(String packageName) {
        return packageName != null && ALLOWED_PACKAGES.contains(packageName);
    }

    static boolean isIgnoredFlags(int flags) {
        return (flags & (Notification.FLAG_GROUP_SUMMARY | Notification.FLAG_ONGOING_EVENT)) != 0;
    }

    static String clamp(String text, int maxChars) {
        if (text == null || text.isEmpty() || maxChars <= 0) return "";
        StringBuilder sb = new StringBuilder(Math.min(text.length(), maxChars));
        boolean lastSpace = false;
        for (int i = 0; i < text.length(); i++) {
            char c = text.charAt(i);
            if (Character.isWhitespace(c) || c < 0x20) {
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
        while (end > 0 && (sb.charAt(end - 1) == ' '
                || Character.isHighSurrogate(sb.charAt(end - 1)))) {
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

    static boolean recordNotice(String key, String rawSender, String rawPreview, long timeMs) {
        if (!active || key == null || key.isEmpty()) return false;
        String sender = clamp(rawSender, MAX_SENDER_CHARS);
        String preview = clamp(rawPreview, MAX_PREVIEW_CHARS);
        if (sender.isEmpty() && preview.isEmpty()) return false;
        String id = sha256HexPrefix(key);
        synchronized (NOTICES) {
            if (!active) return false;
            Iterator<Notice> it = NOTICES.iterator();
            while (it.hasNext()) {
                if (key.equals(it.next().key)) {
                    it.remove();
                    break;
                }
            }
            NOTICES.addFirst(new Notice(key, id, sender, preview, timeMs));
            while (NOTICES.size() > MAX_NOTICES) {
                NOTICES.removeLast();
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
            EPOCH.incrementAndGet();
        }
        if (hadEntries) {
            StencilActivity.wakeCarlyCall();
        }
    }

    static String noticesJson() {
        StringBuilder sb = new StringBuilder();
        sb.append('[');
        synchronized (NOTICES) {
            boolean first = true;
            for (Notice n : NOTICES) {
                if (!first) sb.append(',');
                first = false;
                sb.append("{\"id\":").append(CarlyCallAudio.quoteJson(n.id))
                        .append(",\"sender\":").append(CarlyCallAudio.quoteJson(n.sender))
                        .append(",\"preview\":").append(CarlyCallAudio.quoteJson(n.preview))
                        .append(",\"timeMs\":").append(n.timeMs)
                        .append('}');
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

    private boolean acceptPosted(StatusBarNotification sbn) {
        Notification notification = sbn.getNotification();
        if (notification == null || isIgnoredFlags(notification.flags)) return false;
        Bundle extras = notification.extras;
        String sender = extractExtra(extras, Notification.EXTRA_TITLE);
        if (sender.isEmpty()) {
            sender = extractExtra(extras, Notification.EXTRA_CONVERSATION_TITLE);
        }
        String preview = extractExtra(extras, Notification.EXTRA_BIG_TEXT);
        if (preview.isEmpty()) {
            preview = extractExtra(extras, Notification.EXTRA_TEXT);
        }
        if (preview.isEmpty()) {
            preview = extractExtra(extras, Notification.EXTRA_SUMMARY_TEXT);
        }
        return recordNotice(sbn.getKey(), sender, preview, sbn.getPostTime());
    }

    @Override
    public void onListenerConnected() {
        if (!active) return;
        super.onListenerConnected();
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
        if (changed) {
            StencilActivity.wakeCarlyCall();
        }
    }

    @Override
    public void onNotificationPosted(StatusBarNotification sbn) {
        if (!active) return;
        if (sbn == null || !isAllowedPackage(sbn.getPackageName())) return;
        if (acceptPosted(sbn)) {
            StencilActivity.wakeCarlyCall();
        }
    }

    @Override
    public void onNotificationRemoved(StatusBarNotification sbn) {
        if (!active) return;
        if (sbn == null || !isAllowedPackage(sbn.getPackageName())) return;
        if (removeNotice(sbn.getKey())) {
            StencilActivity.wakeCarlyCall();
        }
    }

    @Override
    public void onListenerDisconnected() {
        clear();
        super.onListenerDisconnected();
    }
}
