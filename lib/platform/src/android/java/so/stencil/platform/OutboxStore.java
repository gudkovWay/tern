package so.stencil.platform;

import android.app.KeyguardManager;
import android.app.job.JobInfo;
import android.app.job.JobScheduler;
import android.content.ComponentName;
import android.content.Context;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Log;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.security.KeyStore;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicLong;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Relay-resilient encrypted phone-to-desktop outbox stored in
 * {@code noBackupFilesDir/outbox/}.
 *
 * Security & UX invariants:
 * - Uses an Android Keystore AES-256-GCM key configured with
 *   {@code setUnlockedDeviceRequired(true)} and WITHOUT
 *   {@code setUserAuthenticationRequired(true)} so queued items stay
 *   cryptographically sealed while locked yet never spam biometric prompts
 *   on Share or background reconnect.
 * - Unsent drafts stay strictly RAM-only in {@link FloatingAssistantService};
 *   only explicitly committed sends enter this store, and temporary plaintext
 *   share copies are deleted immediately after encryption.
 * - Flushes pending items (strict 15-minute TTL) on immediate send,
 *   {@code ACTION_USER_PRESENT}, native QUIC reconnect callback, and
 *   network-constrained {@link JobScheduler} ({@link OutboxFlushJobService}).
 */
final class OutboxStore {
    private static final String TAG = "stencil";
    private static final String KEYSTORE = "AndroidKeyStore";
    private static final String KEY_ALIAS = "stencil_outbox_aes256_v1";
    private static final String TRANSFORMATION = "AES/GCM/NoPadding";
    private static final int GCM_IV_BYTES = 12;
    private static final int GCM_TAG_BITS = 128;
    private static final int FLUSH_JOB_ID = 0x570B;

    private static final ExecutorService IO_EXEC = Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "stencil-outbox");
        t.setDaemon(true);
        return t;
    });
    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final AtomicLong NEXT_REQ_ID = new AtomicLong(1000);
    private static final Set<String> IN_FLIGHT = new HashSet<>();

    private static volatile OutboxCryptoStore cachedStore;

    private OutboxStore() {}

    interface StatusListener {
        void onOutboxStatus(String status, boolean delivered, int pendingItems, int pendingPhotos);
    }

    private static volatile StatusListener statusListener;

    static void setStatusListener(StatusListener listener) {
        statusListener = listener;
    }

    private static synchronized OutboxCryptoStore store(Context context) {
        if (cachedStore == null) {
            File dir = new File(context.getApplicationContext().getNoBackupFilesDir(), "outbox");
            cachedStore = new OutboxCryptoStore(dir, new KeystoreAesGcmEngine());
        }
        return cachedStore;
    }

    static boolean isDeviceLocked(Context context) {
        if (context == null) {
            return true;
        }
        KeyguardManager km = context.getSystemService(KeyguardManager.class);
        return km != null && (km.isDeviceLocked() || km.isKeyguardLocked());
    }

    /** Returns non-PII pending counts (safe even while locked). */
    static OutboxCryptoStore.PendingSummary pendingSummary(Context context) {
        return store(context).pendingSummary(System.currentTimeMillis());
    }

    /**
     * Commits an outbound handoff (with up to 4 images <= 8 MiB each) into the
     * encrypted outbox, deletes source temp share files once sealed, schedules
     * a network-constrained {@link JobScheduler} backup flush, and attempts
     * immediate delivery if unlocked and connected.
     */
    static void enqueueAndSend(
            final Context context,
            final String kind,
            final String title,
            final String text,
            final String url,
            final String prompt,
            final String targetMode,
            final long targetPaneId,
            final String targetCwd,
            final String agent,
            final boolean autoSubmit,
            final List<String> imagePaths,
            final boolean deleteSourceFiles) {
        final Context appCtx = context.getApplicationContext();
        final List<String> pathsCopy = imagePaths != null
                ? new ArrayList<>(imagePaths) : new ArrayList<>();
        IO_EXEC.execute(() -> {
            long now = System.currentTimeMillis();
            String key = UUID.randomUUID().toString();
            List<OutboxCryptoStore.AttachmentBlob> blobs = new ArrayList<>();
            int limit = Math.min(pathsCopy.size(), OutboxCryptoStore.MAX_ATTACHMENTS);
            for (int i = 0; i < limit; i++) {
                String path = pathsCopy.get(i);
                if (path == null || path.isEmpty()) {
                    continue;
                }
                File f = new File(path);
                if (!f.isFile()) {
                    continue;
                }
                try {
                    byte[] raw = readFileCapped(f, OutboxCryptoStore.MAX_ATTACHMENT_BYTES);
                    if (raw != null && raw.length > 0) {
                        blobs.add(new OutboxCryptoStore.AttachmentBlob(
                                f.getName(), mimeForPath(path), raw));
                    }
                } catch (Exception e) {
                    Log.w(TAG, "outbox failed to read attachment " + i, e);
                }
            }

            OutboxCryptoStore.Entry entry = new OutboxCryptoStore.Entry(
                    key,
                    now,
                    now + OutboxCryptoStore.TTL_MS,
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
                    blobs);

            try {
                store(appCtx).enqueue(entry, now);
                if (deleteSourceFiles) {
                    for (String p : pathsCopy) {
                        if (p != null && !p.isEmpty()) {
                            new File(p).delete();
                        }
                    }
                }
            } catch (Exception e) {
                Log.w(TAG, "outbox encrypt/enqueue failed", e);
                notifyStatus("Ошибка сохранения в очередь", false, 0, 0);
                return;
            } finally {
                for (OutboxCryptoStore.AttachmentBlob blob : blobs) {
                    Arrays.fill(blob.data, (byte) 0);
                }
            }

            scheduleFlushJob(appCtx);
            OutboxCryptoStore.PendingSummary sum = store(appCtx).pendingSummary(System.currentTimeMillis());
            notifyStatus(sum.formatQueuedStatus(), false, sum.itemCount, sum.photoCount);
            flushInternal(appCtx, "immediate");
        });
    }

    /**
     * Triggers an async outbox flush (called from {@code ACTION_USER_PRESENT},
     * native QUIC reconnect callback, app unlock, and {@link OutboxFlushJobService}).
     */
    static void requestFlush(final Context context, final String reason) {
        if (context == null) {
            return;
        }
        final Context appCtx = context.getApplicationContext();
        IO_EXEC.execute(() -> flushInternal(appCtx, reason));
    }

    /** Synchronous flush helper for {@link OutboxFlushJobService}; returns true if items remain. */
    static boolean flushFromJob(Context context) {
        if (context == null) {
            return false;
        }
        Context appCtx = context.getApplicationContext();
        flushInternal(appCtx, "job_scheduler");
        return !store(appCtx).pendingSummary(System.currentTimeMillis()).isEmpty();
    }

    /** Called when native code reports delivery outcome for one outbox item. */
    static void onDeliveryResult(
            final Context context,
            final long reqId,
            final String idempotencyKey,
            final boolean ok,
            final String message) {
        final Context appCtx = context != null ? context.getApplicationContext() : null;
        IO_EXEC.execute(() -> {
            synchronized (IN_FLIGHT) {
                if (idempotencyKey != null) {
                    IN_FLIGHT.remove(idempotencyKey);
                }
            }
            if (appCtx == null) {
                return;
            }
            OutboxCryptoStore st = store(appCtx);
            long now = System.currentTimeMillis();
            if (ok && idempotencyKey != null && !idempotencyKey.isEmpty()) {
                st.ackDelivered(idempotencyKey);
                OutboxCryptoStore.PendingSummary sum = st.pendingSummary(now);
                if (sum.isEmpty()) {
                    cancelFlushJob(appCtx);
                    String doneMsg = (message != null && !message.isEmpty())
                            ? message : "Доставлено ✓";
                    notifyStatus(doneMsg, true, 0, 0);
                } else {
                    notifyStatus(sum.formatQueuedStatus(), true, sum.itemCount, sum.photoCount);
                    flushInternal(appCtx, "next_after_ack");
                }
            } else {
                OutboxCryptoStore.PendingSummary sum = st.pendingSummary(now);
                if (!sum.isEmpty()) {
                    scheduleFlushJob(appCtx);
                    notifyStatus(sum.formatQueuedStatus(), false, sum.itemCount, sum.photoCount);
                } else {
                    cancelFlushJob(appCtx);
                    String err = (message != null && !message.isEmpty())
                            ? message : "Не удалось доставить";
                    notifyStatus(err, false, 0, 0);
                }
            }
        });
    }

    private static void flushInternal(Context appCtx, String reason) {
        long now = System.currentTimeMillis();
        OutboxCryptoStore st = store(appCtx);
        List<String> ids = st.pendingIds(now);
        if (ids.isEmpty()) {
            cancelFlushJob(appCtx);
            return;
        }
        if (isDeviceLocked(appCtx) || FloatingAssistantService.isLocked()) {
            scheduleFlushJob(appCtx);
            return;
        }
        for (String id : ids) {
            synchronized (IN_FLIGHT) {
                if (IN_FLIGHT.contains(id)) {
                    continue;
                }
                IN_FLIGHT.add(id);
            }
            OutboxCryptoStore.Entry entry;
            try {
                entry = st.readEntry(id, System.currentTimeMillis());
            } catch (Exception e) {
                synchronized (IN_FLIGHT) {
                    IN_FLIGHT.remove(id);
                }
                Log.w(TAG, "outbox decrypt deferred (" + reason + "): " + e.getMessage());
                scheduleFlushJob(appCtx);
                return;
            }
            if (entry == null) {
                synchronized (IN_FLIGHT) {
                    IN_FLIGHT.remove(id);
                }
                continue;
            }
            int count = entry.attachments.size();
            String[] names = new String[count];
            String[] mimes = new String[count];
            byte[][] bytes = new byte[count][];
            for (int i = 0; i < count; i++) {
                OutboxCryptoStore.AttachmentBlob b = entry.attachments.get(i);
                names[i] = b.name;
                mimes[i] = b.mime;
                bytes[i] = b.data;
            }
            long reqId = NEXT_REQ_ID.getAndIncrement();
            boolean dispatched = StencilActivity.deliverOverlayOutboxItem(
                    reqId,
                    entry.idempotencyKey,
                    entry.kind,
                    entry.title,
                    entry.text,
                    entry.url,
                    entry.prompt,
                    entry.targetMode,
                    entry.targetPaneId,
                    entry.targetCwd,
                    entry.agent,
                    entry.autoSubmit,
                    names,
                    mimes,
                    bytes);
            // Zero decrypted bytes in Java memory immediately after JNI handoff.
            for (int i = 0; i < count; i++) {
                if (bytes[i] != null) {
                    Arrays.fill(bytes[i], (byte) 0);
                }
            }
            if (!dispatched) {
                synchronized (IN_FLIGHT) {
                    IN_FLIGHT.remove(id);
                }
                scheduleFlushJob(appCtx);
                OutboxCryptoStore.PendingSummary sum = st.pendingSummary(System.currentTimeMillis());
                notifyStatus(sum.formatQueuedStatus(), false, sum.itemCount, sum.photoCount);
                return;
            }
        }
    }

    static void scheduleFlushJob(Context context) {
        try {
            JobScheduler scheduler = context.getSystemService(JobScheduler.class);
            if (scheduler == null) {
                return;
            }
            ComponentName service = new ComponentName(context, OutboxFlushJobService.class);
            JobInfo info = new JobInfo.Builder(FLUSH_JOB_ID, service)
                    .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                    .setBackoffCriteria(15_000L, JobInfo.BACKOFF_POLICY_EXPONENTIAL)
                    .setPersisted(false)
                    .build();
            scheduler.schedule(info);
        } catch (Exception e) {
            Log.w(TAG, "failed to schedule outbox flush job", e);
        }
    }

    static void cancelFlushJob(Context context) {
        try {
            JobScheduler scheduler = context.getSystemService(JobScheduler.class);
            if (scheduler != null) {
                scheduler.cancel(FLUSH_JOB_ID);
            }
        } catch (Exception ignored) {
        }
    }

    private static void notifyStatus(
            final String status, final boolean delivered, final int items, final int photos) {
        final StatusListener listener = statusListener;
        if (listener != null) {
            MAIN.post(() -> listener.onOutboxStatus(status, delivered, items, photos));
        }
    }

    private static byte[] readFileCapped(File file, int maxBytes) throws IOException {
        if (file.length() > maxBytes) {
            return null;
        }
        try (FileInputStream in = new FileInputStream(file);
             ByteArrayOutputStream out = new ByteArrayOutputStream()) {
            byte[] buf = new byte[16384];
            int total = 0;
            int n;
            while ((n = in.read(buf)) > 0) {
                total += n;
                if (total > maxBytes) {
                    return null;
                }
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        }
    }

    private static String mimeForPath(String path) {
        String lower = path.toLowerCase();
        if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) {
            return "image/jpeg";
        }
        if (lower.endsWith(".webp")) {
            return "image/webp";
        }
        if (lower.endsWith(".gif")) {
            return "image/gif";
        }
        return "image/png";
    }

    /**
     * Hardware-backed Android Keystore AES-256-GCM cipher configured with
     * {@code setUnlockedDeviceRequired(true)} and strictly WITHOUT
     * {@code setUserAuthenticationRequired(true)}.
     */
    private static final class KeystoreAesGcmEngine implements OutboxCryptoStore.CipherEngine {
        private SecretKey getOrCreateKey() throws Exception {
            KeyStore ks = KeyStore.getInstance(KEYSTORE);
            ks.load(null);
            if (ks.containsAlias(KEY_ALIAS)) {
                KeyStore.Entry entry = ks.getEntry(KEY_ALIAS, null);
                if (entry instanceof KeyStore.SecretKeyEntry) {
                    return ((KeyStore.SecretKeyEntry) entry).getSecretKey();
                }
                ks.deleteEntry(KEY_ALIAS);
            }
            KeyGenerator gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE);
            KeyGenParameterSpec.Builder builder = new KeyGenParameterSpec.Builder(
                    KEY_ALIAS,
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .setRandomizedEncryptionRequired(true);
            if (Build.VERSION.SDK_INT >= 28) {
                builder.setUnlockedDeviceRequired(true);
            }
            gen.init(builder.build());
            return gen.generateKey();
        }

        @Override
        public byte[] encrypt(byte[] plaintext, byte[] aad) throws Exception {
            SecretKey key = getOrCreateKey();
            Cipher cipher = Cipher.getInstance(TRANSFORMATION);
            cipher.init(Cipher.ENCRYPT_MODE, key);
            if (aad != null && aad.length > 0) {
                cipher.updateAAD(aad);
            }
            byte[] ct = cipher.doFinal(plaintext);
            byte[] iv = cipher.getIV();
            if (iv == null || iv.length != GCM_IV_BYTES) {
                throw new IllegalStateException("unexpected GCM IV length");
            }
            byte[] out = new byte[GCM_IV_BYTES + ct.length];
            System.arraycopy(iv, 0, out, 0, GCM_IV_BYTES);
            System.arraycopy(ct, 0, out, GCM_IV_BYTES, ct.length);
            return out;
        }

        @Override
        public byte[] decrypt(byte[] ivAndCiphertext, byte[] aad) throws Exception {
            if (ivAndCiphertext == null || ivAndCiphertext.length <= GCM_IV_BYTES) {
                throw new IllegalArgumentException("ciphertext truncated");
            }
            SecretKey key = getOrCreateKey();
            Cipher cipher = Cipher.getInstance(TRANSFORMATION);
            GCMParameterSpec spec = new GCMParameterSpec(GCM_TAG_BITS, ivAndCiphertext, 0, GCM_IV_BYTES);
            cipher.init(Cipher.DECRYPT_MODE, key, spec);
            if (aad != null && aad.length > 0) {
                cipher.updateAAD(aad);
            }
            return cipher.doFinal(
                    ivAndCiphertext, GCM_IV_BYTES, ivAndCiphertext.length - GCM_IV_BYTES);
        }
    }
}
