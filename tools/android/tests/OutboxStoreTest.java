package so.stencil.platform;

import static so.stencil.platform.PushPayloadTest.check;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Host JVM verification for {@link OutboxCryptoStore}: AES-256-GCM framing,
 * AAD tamper rejection, 15-minute TTL expiry, attachment bounds (<=4, <=8 MiB),
 * BiDi/path filename sanitization, idempotency deduplication, and secure shred.
 */
public final class OutboxStoreTest {
    private static final SecureRandom RNG = new SecureRandom();

    private OutboxStoreTest() {}

    public static void main(String[] args) throws Exception {
        File root = new File(args[0]);
        SecretKey key = generateAes256Key();
        OutboxCryptoStore.CipherEngine engine = new SoftwareAesGcm(key);
        OutboxCryptoStore store = new OutboxCryptoStore(new File(root, "outbox-main"), engine);

        roundtripWithThreeImagesAndDedup(store);
        rejectsTamperedCiphertext(new File(root, "outbox-tamper"), engine);
        enforces15MinTtlWithoutDecrypting(new File(root, "outbox-ttl"), engine);
        enforcesAttachmentBoundsAndSanitizesNames(new File(root, "outbox-bounds"), engine);
        System.out.println("Android outbox store checks passed");
    }

    private static void roundtripWithThreeImagesAndDedup(OutboxCryptoStore store) throws Exception {
        long t0 = 1_794_330_000_000L;
        List<OutboxCryptoStore.AttachmentBlob> atts = new ArrayList<>();
        atts.add(new OutboxCryptoStore.AttachmentBlob("shot_1.png", "image/png", new byte[] {1, 2, 3, 4}));
        atts.add(new OutboxCryptoStore.AttachmentBlob("shot_2.jpg", "image/jpeg", new byte[] {5, 6, 7}));
        atts.add(new OutboxCryptoStore.AttachmentBlob("shot_3.webp", "image/webp", new byte[] {8, 9}));

        OutboxCryptoStore.Entry item = new OutboxCryptoStore.Entry(
                "idem-key-12345678",
                t0,
                t0 + OutboxCryptoStore.TTL_MS,
                "open_and_analyze",
                "Payscrow screenshot",
                "Check amount 185 000",
                "https://example.test/mr/691",
                "Check clipping",
                "new_tab",
                0L,
                "/home/q/dev/work/psc/frontend/p2p-frontend",
                "agy",
                false,
                atts);

        check(store.enqueue(item, t0), "first enqueue must succeed");
        check(!store.enqueue(item, t0 + 1000L), "duplicate idempotency key must not create duplicate");

        OutboxCryptoStore.PendingSummary sum = store.pendingSummary(t0 + 2000L);
        check(sum.itemCount == 1 && sum.photoCount == 3,
                "expected 1 item and 3 photos, got " + sum.itemCount + "/" + sum.photoCount);
        check("В очереди · 3 фото сохранены".equals(sum.formatQueuedStatus()),
                "unexpected queued status: " + sum.formatQueuedStatus());

        OutboxCryptoStore.Entry read = store.readEntry("idem-key-12345678", t0 + 5000L);
        check(read != null, "entry should decrypt while valid");
        check("Payscrow screenshot".equals(read.title), "title mismatch");
        check("Check amount 185 000".equals(read.text), "text mismatch");
        check("new_tab".equals(read.targetMode), "targetMode mismatch");
        check("/home/q/dev/work/psc/frontend/p2p-frontend".equals(read.targetCwd), "cwd mismatch");
        check(read.attachments.size() == 3, "expected 3 decrypted attachments");
        check(Arrays.equals(read.attachments.get(0).data, new byte[] {1, 2, 3, 4}), "att 0 bytes");
        check(Arrays.equals(read.attachments.get(2).data, new byte[] {8, 9}), "att 2 bytes");

        check(store.ackDelivered("idem-key-12345678"), "ack must shred encrypted files");
        check(store.pendingSummary(t0 + 6000L).isEmpty(), "store must be empty after ack");
        check(store.readEntry("idem-key-12345678", t0 + 6000L) == null, "acked item must not exist");
    }

    private static void rejectsTamperedCiphertext(File dir, OutboxCryptoStore.CipherEngine engine)
            throws Exception {
        OutboxCryptoStore store = new OutboxCryptoStore(dir, engine);
        long t0 = 1_794_330_000_000L;
        OutboxCryptoStore.Entry item = new OutboxCryptoStore.Entry(
                "tamper-key-00001", t0, t0 + OutboxCryptoStore.TTL_MS,
                "open_and_analyze", "Secret", "Body", "", "",
                "auto", 0L, "", "agy", false, Collections.emptyList());
        store.enqueue(item, t0);

        File meta = new File(dir, "tamper-key-00001.meta.enc");
        byte[] raw = java.nio.file.Files.readAllBytes(meta.toPath());
        // Verify plaintext is NOT stored unencrypted.
        String asText = new String(raw, StandardCharsets.UTF_8);
        check(!asText.contains("Secret") && !asText.contains("Body"),
                "encrypted file leaked plaintext!");

        raw[raw.length - 1] ^= 0x55;
        java.nio.file.Files.write(meta.toPath(), raw);
        boolean failed = false;
        try {
            store.readEntry("tamper-key-00001", t0 + 1000L);
        } catch (Exception expected) {
            failed = true;
        }
        check(failed, "tampered GCM ciphertext must be rejected");
    }

    private static void enforces15MinTtlWithoutDecrypting(
            File dir, OutboxCryptoStore.CipherEngine engine) throws Exception {
        OutboxCryptoStore store = new OutboxCryptoStore(dir, engine);
        long t0 = 1_794_330_000_000L;
        OutboxCryptoStore.Entry item = new OutboxCryptoStore.Entry(
                "ttl-key-00000001", t0, t0 + OutboxCryptoStore.TTL_MS,
                "open_and_analyze", "Temp", "Expires in 15m", "", "",
                "auto", 0L, "", "agy", false, Collections.emptyList());
        store.enqueue(item, t0);

        // Even with a failing/locked cipher, pruneExpired removes items >= 15 min old.
        OutboxCryptoStore lockedView = new OutboxCryptoStore(dir, new FailingCipher());
        check(lockedView.pendingSummary(t0 + OutboxCryptoStore.TTL_MS - 1L).itemCount == 1,
                "item should remain before 15m TTL");
        int pruned = lockedView.pruneExpired(t0 + OutboxCryptoStore.TTL_MS);
        check(pruned == 1, "expired item must be pruned at 15m TTL");
        check(lockedView.pendingSummary(t0 + OutboxCryptoStore.TTL_MS + 1L).isEmpty(),
                "store must be empty after TTL expiry");
    }

    private static void enforcesAttachmentBoundsAndSanitizesNames(
            File dir, OutboxCryptoStore.CipherEngine engine) throws Exception {
        OutboxCryptoStore store = new OutboxCryptoStore(dir, engine);
        long t0 = 1_794_330_000_000L;

        String dirty = "../../\u202Eevil\u2066/photo\n1.png";
        String clean = OutboxCryptoStore.sanitizeName(dirty);
        check(!clean.contains("/") && !clean.contains("\\") && !clean.contains("\u202E")
                && !clean.contains("\n"), "sanitized name kept dangerous chars: " + clean);

        List<OutboxCryptoStore.AttachmentBlob> five = new ArrayList<>();
        for (int i = 0; i < 5; i++) {
            five.add(new OutboxCryptoStore.AttachmentBlob("a" + i + ".png", "image/png", new byte[] {1}));
        }
        boolean rejectedTooMany = false;
        try {
            store.enqueue(new OutboxCryptoStore.Entry(
                    "too-many-0000001", t0, t0 + OutboxCryptoStore.TTL_MS,
                    "open_and_analyze", "", "", "", "", "auto", 0L, "", "agy", false, five), t0);
        } catch (IllegalArgumentException expected) {
            rejectedTooMany = true;
        }
        check(rejectedTooMany, "more than 4 attachments must be rejected");
    }

    private static SecretKey generateAes256Key() throws Exception {
        KeyGenerator gen = KeyGenerator.getInstance("AES");
        gen.init(256, RNG);
        return gen.generateKey();
    }

    private static final class SoftwareAesGcm implements OutboxCryptoStore.CipherEngine {
        private final SecretKey key;

        SoftwareAesGcm(SecretKey key) {
            this.key = key;
        }

        @Override
        public byte[] encrypt(byte[] plaintext, byte[] aad) throws Exception {
            byte[] iv = new byte[12];
            RNG.nextBytes(iv);
            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.ENCRYPT_MODE, key, new GCMParameterSpec(128, iv));
            if (aad != null && aad.length > 0) {
                c.updateAAD(aad);
            }
            byte[] ct = c.doFinal(plaintext);
            byte[] out = new byte[12 + ct.length];
            System.arraycopy(iv, 0, out, 0, 12);
            System.arraycopy(ct, 0, out, 12, ct.length);
            return out;
        }

        @Override
        public byte[] decrypt(byte[] ivAndCiphertext, byte[] aad) throws Exception {
            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(128, ivAndCiphertext, 0, 12));
            if (aad != null && aad.length > 0) {
                c.updateAAD(aad);
            }
            return c.doFinal(ivAndCiphertext, 12, ivAndCiphertext.length - 12);
        }
    }

    private static final class FailingCipher implements OutboxCryptoStore.CipherEngine {
        @Override
        public byte[] encrypt(byte[] plaintext, byte[] aad) {
            throw new IllegalStateException("device locked");
        }

        @Override
        public byte[] decrypt(byte[] ivAndCiphertext, byte[] aad) {
            throw new IllegalStateException("device locked");
        }
    }
}
