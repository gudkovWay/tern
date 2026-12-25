package so.stencil.platform;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.security.SecureRandom;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Comparator;
import java.util.List;
import java.util.regex.Pattern;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Encrypted, TTL-bounded on-disk queue for committed phone-to-desktop handoffs
 * (metadata + up to 4 binary attachments, each up to 8 MiB).
 *
 * Pure Java (no Android SDK dependency) so host JVM tests can verify AES-256-GCM
 * framing, AAD tamper rejection, 15-minute TTL pruning, attachment limits,
 * idempotency deduplication, and secure shredding without an emulator.
 */
final class OutboxCryptoStore {
    static final long TTL_MS = 15L * 60L * 1000L;
    static final int MAX_ITEMS = 32;
    static final int MAX_ATTACHMENTS = 4;
    static final int MAX_ATTACHMENT_BYTES = 8 * 1024 * 1024;

    private static final String SUFFIX_TTL = ".ttl";
    private static final String SUFFIX_META = ".meta.enc";
    private static final Pattern SAFE_ID = Pattern.compile("^[A-Za-z0-9_-]{8,64}$");

    /** Pluggable AEAD engine (Android Keystore AES-256-GCM in production; software GCM in host tests). */
    interface CipherEngine {
        byte[] encrypt(byte[] plaintext, byte[] aad) throws Exception;
        byte[] decrypt(byte[] ivAndCiphertext, byte[] aad) throws Exception;
    }

    /** One binary attachment stored alongside a queued handoff. */
    static final class AttachmentBlob {
        final String name;
        final String mime;
        final byte[] data;

        AttachmentBlob(String name, String mime, byte[] data) {
            this.name = sanitizeName(name);
            this.mime = (mime == null || mime.trim().isEmpty()) ? "image/png" : mime.trim();
            this.data = data != null ? data : new byte[0];
        }
    }

    /** Complete committed outbound handoff item. */
    static final class Entry {
        final String idempotencyKey;
        final long createdAtMs;
        final long expiresAtMs;
        final String kind;
        final String title;
        final String text;
        final String url;
        final String prompt;
        final String targetMode;
        final long targetPaneId;
        final String targetCwd;
        final String agent;
        final boolean autoSubmit;
        final List<AttachmentBlob> attachments;

        Entry(
                String idempotencyKey,
                long createdAtMs,
                long expiresAtMs,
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
                List<AttachmentBlob> attachments) {
            this.idempotencyKey = idempotencyKey;
            this.createdAtMs = createdAtMs;
            this.expiresAtMs = expiresAtMs;
            this.kind = nonNull(kind, "open_and_analyze");
            this.title = nonNull(title, "");
            this.text = nonNull(text, "");
            this.url = nonNull(url, "");
            this.prompt = nonNull(prompt, "");
            this.targetMode = nonNull(targetMode, "auto");
            this.targetPaneId = targetPaneId;
            this.targetCwd = nonNull(targetCwd, "");
            this.agent = nonNull(agent, "agy");
            this.autoSubmit = autoSubmit;
            this.attachments = attachments != null
                    ? Collections.unmodifiableList(new ArrayList<>(attachments))
                    : Collections.emptyList();
        }
    }

    /** Non-PII summary readable even while the device is locked (counts only). */
    static final class PendingSummary {
        final int itemCount;
        final int photoCount;

        PendingSummary(int itemCount, int photoCount) {
            this.itemCount = itemCount;
            this.photoCount = photoCount;
        }

        boolean isEmpty() {
            return itemCount <= 0;
        }

        /** Formats crisp Russian status copy without leaking any payload contents. */
        String formatQueuedStatus() {
            if (itemCount <= 0) {
                return "";
            }
            if (photoCount > 0) {
                if (photoCount == 1) {
                    return "В очереди · 1 фото сохранено";
                }
                return "В очереди · " + photoCount + " фото сохранены";
            }
            if (itemCount == 1) {
                return "В очереди · ждёт связь";
            }
            return "В очереди (" + itemCount + ") · ждёт связь";
        }
    }

    private final File dir;
    private final CipherEngine cipher;

    OutboxCryptoStore(File dir, CipherEngine cipher) {
        this.dir = dir;
        this.cipher = cipher;
    }

    /**
     * Encrypts and persists {@code entry} atomically. Duplicate {@code idempotencyKey}
     * entries are ignored without creating duplicates.
     */
    synchronized boolean enqueue(Entry entry, long nowMs) throws Exception {
        if (entry == null || !isSafeId(entry.idempotencyKey)) {
            throw new IllegalArgumentException("invalid idempotency key");
        }
        if (entry.attachments.size() > MAX_ATTACHMENTS) {
            throw new IllegalArgumentException("too many attachments: " + entry.attachments.size());
        }
        for (AttachmentBlob blob : entry.attachments) {
            if (blob.data.length > MAX_ATTACHMENT_BYTES) {
                throw new IllegalArgumentException("attachment exceeds 8 MiB limit");
            }
        }
        ensureDir();
        pruneExpired(nowMs);

        if (ttlFile(entry.idempotencyKey).exists() && metaFile(entry.idempotencyKey).exists()) {
            return false;
        }
        enforceCapacity();

        JSONObject meta = new JSONObject();
        meta.put("v", 1);
        meta.put("idempotencyKey", entry.idempotencyKey);
        meta.put("createdAtMs", entry.createdAtMs);
        meta.put("expiresAtMs", entry.expiresAtMs);
        meta.put("kind", entry.kind);
        meta.put("title", entry.title);
        meta.put("text", entry.text);
        meta.put("url", entry.url);
        meta.put("prompt", entry.prompt);
        meta.put("targetMode", entry.targetMode);
        meta.put("targetPaneId", entry.targetPaneId);
        meta.put("targetCwd", entry.targetCwd);
        meta.put("agent", entry.agent);
        meta.put("autoSubmit", entry.autoSubmit);

        JSONArray atts = new JSONArray();
        for (int i = 0; i < entry.attachments.size(); i++) {
            AttachmentBlob blob = entry.attachments.get(i);
            JSONObject obj = new JSONObject();
            obj.put("name", blob.name);
            obj.put("mime", blob.mime);
            obj.put("size", blob.data.length);
            atts.put(obj);

            byte[] encAtt = cipher.encrypt(blob.data, aadAttachment(entry.idempotencyKey, i));
            writeAtomic(attFile(entry.idempotencyKey, i), encAtt);
        }
        meta.put("attachments", atts);

        byte[] metaPlain = meta.toString().getBytes(StandardCharsets.UTF_8);
        try {
            byte[] metaEnc = cipher.encrypt(metaPlain, aadMeta(entry.idempotencyKey));
            writeAtomic(metaFile(entry.idempotencyKey), metaEnc);
        } finally {
            Arrays.fill(metaPlain, (byte) 0);
        }

        // Write non-PII marker last so partial writes never become visible.
        String marker = entry.createdAtMs + ":" + entry.expiresAtMs + ":" + entry.attachments.size();
        writeAtomic(ttlFile(entry.idempotencyKey), marker.getBytes(StandardCharsets.US_ASCII));
        return true;
    }

    /** Deletes expired entries (TTL >= 15 min) without needing Keystore decryption. */
    synchronized int pruneExpired(long nowMs) {
        if (!dir.isDirectory()) {
            return 0;
        }
        File[] files = dir.listFiles();
        if (files == null) {
            return 0;
        }
        int removed = 0;
        for (File file : files) {
            String name = file.getName();
            if (!name.endsWith(SUFFIX_TTL)) {
                continue;
            }
            String id = name.substring(0, name.length() - SUFFIX_TTL.length());
            Marker marker = readMarker(file);
            if (marker == null || nowMs >= marker.expiresAtMs) {
                shredItemFiles(id);
                removed++;
            }
        }
        return removed;
    }

    /** Returns non-PII pending counts (safe to call even when device is locked). */
    synchronized PendingSummary pendingSummary(long nowMs) {
        pruneExpired(nowMs);
        List<ItemHeader> headers = listHeaders();
        int photos = 0;
        for (ItemHeader h : headers) {
            photos += h.attachmentCount;
        }
        return new PendingSummary(headers.size(), photos);
    }

    /** Returns queued idempotency keys in oldest-first FIFO order. */
    synchronized List<String> pendingIds(long nowMs) {
        pruneExpired(nowMs);
        List<ItemHeader> headers = listHeaders();
        List<String> ids = new ArrayList<>(headers.size());
        for (ItemHeader h : headers) {
            ids.add(h.id);
        }
        return ids;
    }

    /**
     * Decrypts and returns one queued entry by {@code idempotencyKey}, or {@code null}
     * if missing or expired. Throws if the AEAD engine is locked or tampered.
     */
    synchronized Entry readEntry(String idempotencyKey, long nowMs) throws Exception {
        if (!isSafeId(idempotencyKey)) {
            return null;
        }
        File mf = metaFile(idempotencyKey);
        File tf = ttlFile(idempotencyKey);
        if (!mf.isFile() || !tf.isFile()) {
            return null;
        }
        Marker marker = readMarker(tf);
        if (marker == null || nowMs >= marker.expiresAtMs) {
            shredItemFiles(idempotencyKey);
            return null;
        }
        byte[] metaEnc = readAll(mf);
        byte[] metaPlain = cipher.decrypt(metaEnc, aadMeta(idempotencyKey));
        JSONObject meta;
        try {
            meta = new JSONObject(new String(metaPlain, StandardCharsets.UTF_8));
        } finally {
            Arrays.fill(metaPlain, (byte) 0);
        }
        long expiresAtMs = meta.optLong("expiresAtMs", 0L);
        if (expiresAtMs <= nowMs) {
            shredItemFiles(idempotencyKey);
            return null;
        }
        String storedKey = meta.optString("idempotencyKey", "");
        if (!idempotencyKey.equals(storedKey)) {
            throw new SecurityException("idempotency key mismatch");
        }
        JSONArray attArr = meta.optJSONArray("attachments");
        List<AttachmentBlob> attachments = new ArrayList<>();
        if (attArr != null) {
            int count = Math.min(attArr.length(), MAX_ATTACHMENTS);
            for (int i = 0; i < count; i++) {
                JSONObject obj = attArr.optJSONObject(i);
                if (obj == null) {
                    continue;
                }
                File af = attFile(idempotencyKey, i);
                if (!af.isFile()) {
                    throw new IOException("missing encrypted attachment " + i);
                }
                byte[] attEnc = readAll(af);
                byte[] attPlain = cipher.decrypt(attEnc, aadAttachment(idempotencyKey, i));
                attachments.add(new AttachmentBlob(
                        obj.optString("name", "image_" + i + ".png"),
                        obj.optString("mime", "image/png"),
                        attPlain));
            }
        }
        return new Entry(
                idempotencyKey,
                meta.optLong("createdAtMs", marker.createdAtMs),
                expiresAtMs,
                meta.optString("kind", "open_and_analyze"),
                meta.optString("title", ""),
                meta.optString("text", ""),
                meta.optString("url", ""),
                meta.optString("prompt", ""),
                meta.optString("targetMode", "auto"),
                meta.optLong("targetPaneId", 0L),
                meta.optString("targetCwd", ""),
                meta.optString("agent", "agy"),
                meta.optBoolean("autoSubmit", false),
                attachments);
    }

    /** Shreds and removes all encrypted files for {@code idempotencyKey} on ACK. */
    synchronized boolean ackDelivered(String idempotencyKey) {
        if (!isSafeId(idempotencyKey)) {
            return false;
        }
        return shredItemFiles(idempotencyKey);
    }

    /** Shreds every file in the outbox directory. */
    synchronized void clearAll() {
        if (!dir.isDirectory()) {
            return;
        }
        File[] files = dir.listFiles();
        if (files == null) {
            return;
        }
        for (File file : files) {
            shredFile(file);
        }
    }

    static boolean isSafeId(String id) {
        return id != null && SAFE_ID.matcher(id).matches();
    }

    static String sanitizeName(String raw) {
        if (raw == null) {
            return "image.png";
        }
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < raw.length(); i++) {
            char c = raw.charAt(i);
            // Strip path separators, control chars, and Unicode BiDi overrides.
            if (c == '/' || c == '\\' || c < 0x20 || c == 0x7F
                    || (c >= 0x202A && c <= 0x202E)
                    || (c >= 0x2066 && c <= 0x2069)
                    || c == 0x200E || c == 0x200F) {
                continue;
            }
            sb.append(c);
            if (sb.length() >= 80) {
                break;
            }
        }
        String out = sb.toString().trim();
        if (out.isEmpty() || ".".equals(out) || "..".equals(out)) {
            return "image.png";
        }
        return out;
    }

    private void ensureDir() throws IOException {
        if (!dir.isDirectory() && !dir.mkdirs()) {
            throw new IOException("cannot create outbox dir: " + dir);
        }
        dir.setReadable(false, false);
        dir.setReadable(true, true);
        dir.setWritable(false, false);
        dir.setWritable(true, true);
        dir.setExecutable(false, false);
        dir.setExecutable(true, true);
    }

    private void enforceCapacity() {
        List<ItemHeader> headers = listHeaders();
        while (headers.size() >= MAX_ITEMS) {
            ItemHeader oldest = headers.remove(0);
            shredItemFiles(oldest.id);
        }
    }

    private List<ItemHeader> listHeaders() {
        List<ItemHeader> out = new ArrayList<>();
        if (!dir.isDirectory()) {
            return out;
        }
        File[] files = dir.listFiles();
        if (files == null) {
            return out;
        }
        for (File file : files) {
            String name = file.getName();
            if (!name.endsWith(SUFFIX_TTL)) {
                continue;
            }
            String id = name.substring(0, name.length() - SUFFIX_TTL.length());
            if (!isSafeId(id)) {
                continue;
            }
            Marker m = readMarker(file);
            if (m != null) {
                out.add(new ItemHeader(id, m.createdAtMs, m.expiresAtMs, m.attachmentCount));
            }
        }
        Collections.sort(out, new Comparator<ItemHeader>() {
            @Override
            public int compare(ItemHeader a, ItemHeader b) {
                int c = Long.compare(a.createdAtMs, b.createdAtMs);
                return c != 0 ? c : a.id.compareTo(b.id);
            }
        });
        return out;
    }

    private boolean shredItemFiles(String id) {
        boolean any = false;
        any |= shredFile(ttlFile(id));
        any |= shredFile(metaFile(id));
        for (int i = 0; i < MAX_ATTACHMENTS; i++) {
            any |= shredFile(attFile(id, i));
        }
        return any;
    }

    private static boolean shredFile(File file) {
        if (file == null || !file.exists()) {
            return false;
        }
        try {
            long len = file.length();
            if (len > 0 && len <= MAX_ATTACHMENT_BYTES + 4096L) {
                try (FileOutputStream out = new FileOutputStream(file)) {
                    byte[] zeros = new byte[(int) Math.min(len, 16384L)];
                    long left = len;
                    while (left > 0) {
                        int n = (int) Math.min(left, zeros.length);
                        out.write(zeros, 0, n);
                        left -= n;
                    }
                    out.getFD().sync();
                }
            }
        } catch (IOException ignored) {
            // Still delete even if overwrite failed.
        }
        return file.delete();
    }

    private File ttlFile(String id) {
        return new File(dir, id + SUFFIX_TTL);
    }

    private File metaFile(String id) {
        return new File(dir, id + SUFFIX_META);
    }

    private File attFile(String id, int idx) {
        return new File(dir, id + ".att." + idx + ".enc");
    }

    private static byte[] aadMeta(String id) {
        return ("outbox:meta:" + id).getBytes(StandardCharsets.UTF_8);
    }

    private static byte[] aadAttachment(String id, int idx) {
        return ("outbox:att:" + id + ":" + idx).getBytes(StandardCharsets.UTF_8);
    }

    private static void writeAtomic(File target, byte[] bytes) throws IOException {
        File tmp = new File(target.getParentFile(), target.getName() + ".tmp");
        try (FileOutputStream out = new FileOutputStream(tmp)) {
            out.write(bytes);
            out.getFD().sync();
        }
        tmp.setReadable(false, false);
        tmp.setReadable(true, true);
        tmp.setWritable(false, false);
        tmp.setWritable(true, true);
        try {
            Files.move(tmp.toPath(), target.toPath(),
                    StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE);
        } catch (IOException atomicFallback) {
            Files.move(tmp.toPath(), target.toPath(), StandardCopyOption.REPLACE_EXISTING);
        }
    }

    private static byte[] readAll(File file) throws IOException {
        try (FileInputStream in = new FileInputStream(file);
             ByteArrayOutputStream out = new ByteArrayOutputStream()) {
            byte[] buf = new byte[16384];
            int n;
            while ((n = in.read(buf)) > 0) {
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        }
    }

    private static Marker readMarker(File file) {
        try {
            String raw = new String(readAll(file), StandardCharsets.US_ASCII).trim();
            String[] parts = raw.split(":");
            if (parts.length != 3) {
                return null;
            }
            long created = Long.parseLong(parts[0]);
            long expires = Long.parseLong(parts[1]);
            int attCount = Math.max(0, Math.min(MAX_ATTACHMENTS, Integer.parseInt(parts[2])));
            return new Marker(created, expires, attCount);
        } catch (Exception ignored) {
            return null;
        }
    }

    private static String nonNull(String s, String fallback) {
        return s != null ? s : fallback;
    }

    private static final class Marker {
        final long createdAtMs;
        final long expiresAtMs;
        final int attachmentCount;

        Marker(long createdAtMs, long expiresAtMs, int attachmentCount) {
            this.createdAtMs = createdAtMs;
            this.expiresAtMs = expiresAtMs;
            this.attachmentCount = attachmentCount;
        }
    }

    private static final class ItemHeader {
        final String id;
        final long createdAtMs;
        final long expiresAtMs;
        final int attachmentCount;

        ItemHeader(String id, long createdAtMs, long expiresAtMs, int attachmentCount) {
            this.id = id;
            this.createdAtMs = createdAtMs;
            this.expiresAtMs = expiresAtMs;
            this.attachmentCount = attachmentCount;
        }
    }
}
