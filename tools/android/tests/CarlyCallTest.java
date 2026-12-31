package so.stencil.platform;

import android.app.Notification;
import android.media.AudioDeviceInfo;
import java.util.Arrays;

/** Host-JVM tests against production code; no Android runtime or microphone. */
public final class CarlyCallTest {
    private static void require(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }

    private static byte[] frame(int sample) {
        byte[] pcm = new byte[CarlyCallService.FRAME_BYTES];
        for (int i = 0; i < pcm.length; i += 2) {
            pcm[i] = (byte) sample;
            pcm[i + 1] = (byte) (sample >> 8);
        }
        return pcm;
    }

    private static byte[] taggedFrame(byte tag) {
        byte[] pcm = new byte[CarlyCallService.FRAME_BYTES];
        Arrays.fill(pcm, tag);
        return pcm;
    }

    private static void captureRing() {
        CarlyCallAudio.FrameRing ring =
                new CarlyCallAudio.FrameRing(CarlyCallService.MAX_CAPTURE_FRAMES);
        require(ring.isEmpty() && ring.drainConcatenated() == null, "empty capture ring");
        for (int i = 0; i < 55; i++) {
            ring.offer(taggedFrame((byte) i), 0, CarlyCallService.FRAME_BYTES);
        }
        require(ring.size() == 50, "capture ring capped at 50 frames");
        require(ring.dropped() == 5, "capture ring drops oldest on overflow");
        byte[] drained = ring.drainConcatenated();
        require(drained != null && drained.length == 50 * CarlyCallService.FRAME_BYTES,
                "drained 50 concatenated 1920-byte frames");
        require(drained[0] == 5, "oldest retained frame is #5");
        require(drained[drained.length - 1] == 54, "newest retained frame is #54");
        require(ring.isEmpty() && ring.drainConcatenated() == null, "ring empty after drain");

        ring.offer(taggedFrame((byte) 7), 0, CarlyCallService.FRAME_BYTES);
        ring.clear();
        require(ring.isEmpty() && ring.drainConcatenated() == null, "clear wipes queue");
    }

    private static void playbackBufferAndFlush() throws InterruptedException {
        final long[] now = new long[] {1000L};
        CarlyCallAudio.PlaybackBuffer buf =
                new CarlyCallAudio.PlaybackBuffer(CarlyCallAudio.MAX_PLAYBACK_FRAMES, () -> now[0]);
        require(!buf.isSpeaking(), "idle buffer is not speaking");
        require(!buf.isPrimed(), "idle buffer is not primed");
        require(!buf.consumeFlush(), "no pending flush initially");

        // Pre-buffer gate: a single 20 ms frame must NOT release playback until 2 frames (40 ms) are queued.
        require(buf.write(taggedFrame((byte) 1)), "first single frame transitions speaking false->true");
        require(buf.queuedFrames() == 1 && !buf.isPrimed(), "1 frame is not primed yet");
        require(buf.pollNext(10L) == null, "1 frame held back by 2-frame pre-buffer");
        require(!buf.write(taggedFrame((byte) 2)), "2nd frame keeps speaking true");
        require(buf.isPrimed(), "2nd frame primes playback buffer");

        CarlyCallAudio.PlaybackItem p1 = buf.pollNext(10L);
        require(p1 != null && p1.pcm[0] == 1, "first pre-buffered frame polled");
        CarlyCallAudio.PlaybackItem p2 = buf.pollNext(10L);
        require(p2 != null && p2.pcm[0] == 2, "second pre-buffered frame polled while primed");
        require(buf.queuedFrames() == 0 && buf.isSpeaking(), "speaking active immediately after burst");
        require(!buf.markIdleIfSilent(), "cannot mark idle inside 250 ms speaking window");
        now[0] += 250L;
        require(buf.isSpeaking() && !buf.markIdleIfSilent(), "speaking active at 250 ms boundary");
        now[0] += 1L;
        require(!buf.isSpeaking(), "speaking clears after 250 ms idle");
        require(buf.markIdleIfSilent() && !buf.isPrimed(), "idle reset clears primed state");

        // Orphan single frame expires cleanly after SPEAKING_WINDOW_MS without starting playback.
        require(buf.write(taggedFrame((byte) 3)), "orphan frame sets speaking");
        require(!buf.isPrimed() && !buf.expireStaleUnprimed(), "fresh orphan frame retained");
        now[0] += 251L;
        require(buf.expireStaleUnprimed(), "stale orphan frame expired");
        require(buf.queuedFrames() == 0 && !buf.isSpeaking(), "expired orphan frame cleared");

        // Enqueue 20 frames in one write (16 max -> 4 oldest dropped).
        byte[] batch = new byte[20 * CarlyCallAudio.FRAME_BYTES];
        for (int i = 0; i < 20; i++) {
            Arrays.fill(batch, i * CarlyCallAudio.FRAME_BYTES,
                    (i + 1) * CarlyCallAudio.FRAME_BYTES, (byte) (i + 1));
        }
        require(buf.write(batch), "batch write transitions speaking false->true");
        require(!buf.write(taggedFrame((byte) 21)), "subsequent write keeps speaking true");
        require(buf.isPrimed(), "batch write primes buffer");
        require(buf.queuedFrames() == 16, "playback capped at 16 frames");
        require(buf.droppedFrames() == 5, "playback dropped 5 oldest frames");
        require(buf.isSpeaking(), "buffer speaking with queued frames");

        CarlyCallAudio.PlaybackItem first = buf.pollNext(10L);
        require(first != null && first.pcm.length == CarlyCallAudio.FRAME_BYTES, "polled frame");
        require(first.pcm[0] == 6, "oldest remaining playback frame is #6");

        long genBefore = buf.generation();
        require(buf.flush(), "flush reports speaking->silent transition");
        require(buf.generation() == genBefore + 1, "flush bumps generation");
        require(!buf.isPrimed(), "flush clears primed state");
        require(buf.queuedFrames() == 0 && !buf.isSpeaking(), "flush clears queue and speaking");
        // Pending flush must make pollNext return null until playbackLoop consumes the flush.
        require(buf.write(taggedFrame((byte) 9)) && !buf.write(taggedFrame((byte) 10)),
                "write two frames after flush");
        require(buf.pollNext(10L) == null, "pollNext yields null while flush is pending");
        require(buf.consumeFlush(), "consumeFlush observes pending flush once");
        require(!buf.consumeFlush(), "consumeFlush clears flag");

        CarlyCallAudio.PlaybackItem post1 = buf.pollNext(10L);
        CarlyCallAudio.PlaybackItem post2 = buf.pollNext(10L);
        require(post1 != null && post1.pcm[0] == 9 && post2 != null && post2.pcm[0] == 10,
                "polled post-flush frames after consumeFlush");
        now[0] += 250L;
        require(buf.isSpeaking(), "speaking active at 250 ms boundary");
        now[0] += 1L;
        require(!buf.isSpeaking(), "speaking clears after 250 ms idle");

        buf.close();
        require(!buf.write(taggedFrame((byte) 1)) && !buf.isSpeaking(), "closed buffer ignores writes");
    }

    private static void rmsAndStatusJson() {
        require(CarlyCallService.computeRmsLevel(null, 0, 0) == 0f, "null rms");
        require(CarlyCallService.computeRmsLevel(frame(0), 0, CarlyCallService.FRAME_BYTES) == 0f,
                "silence rms");
        float speech = CarlyCallService.computeRmsLevel(frame(-2048), 0, CarlyCallService.FRAME_BYTES);
        require(speech > 0.1f && speech < 1.0f, "speech rms in range: " + speech);
        float max = CarlyCallService.computeRmsLevel(frame(Short.MIN_VALUE), 0, CarlyCallService.FRAME_BYTES);
        require(max == 1.0f, "full scale rms clamped to 1.0");

        String json = CarlyCallService.statusJson(
                true, 42L, false, true, true, false, 0.25f, 1200L, "err \"quote\"\nline");
        String expected = "{\"active\":true,\"epoch\":42,\"muted\":false,\"silenced\":true,"
                + "\"headset\":true,\"speaking\":false,\"level\":0.25,\"capturedMs\":1200,"
                + "\"error\":\"err \\\"quote\\\"\\nline\"}";
        require(expected.equals(json), "status json mismatch: " + json);

        String idle = CarlyCallService.status();
        require(idle.contains("\"active\":false") && idle.contains("\"capturedMs\":0")
                && idle.contains("\"error\":null"), "idle status json: " + idle);

        // quoteJson unpaired UTF-16 surrogate sanitization
        require("\"hi \uD83D\uDE00!\"".equals(CarlyCallAudio.quoteJson("hi \uD83D\uDE00!")),
                "valid surrogate pair preserved");
        require("\"a\uFFFD\"".equals(CarlyCallAudio.quoteJson("a\uD83D")),
                "trailing high surrogate replaced with U+FFFD");
        require("\"a\uFFFDb\"".equals(CarlyCallAudio.quoteJson("a\uD83Db")),
                "lone high surrogate before BMP replaced with U+FFFD");
        require("\"\uFFFDa\"".equals(CarlyCallAudio.quoteJson("\uDE00a")),
                "lone low surrogate replaced with U+FFFD");
        require("\"\uFFFD\uFFFD\"".equals(CarlyCallAudio.quoteJson("\uDE00\uD83D")),
                "reversed surrogate pair replaced with U+FFFD");
        require("\"\uFFFD\uD83D\uDE00\"".equals(CarlyCallAudio.quoteJson("\uD83D\uD83D\uDE00")),
                "lone high surrogate before valid pair sanitized without corrupting pair");
    }

    private static void ownership() {
        require(!VoiceRecorder.reserveCall(0), "zero epoch");
        require(VoiceRecorder.reserveCall(7), "first call");
        require(!VoiceRecorder.isRecording() && VoiceRecorder.recordingStatus() == null,
                "call presented as dictation");
        VoiceRecorder.cancel();
        VoiceRecorder.releaseCall(6);
        require(!VoiceRecorder.reserveCall(8), "foreign cancellation released microphone");
        VoiceRecorder.releaseCall(7);
        require(VoiceRecorder.reserveCall(8), "new call refused");
        VoiceRecorder.releaseCall(7);
        require(!VoiceRecorder.reserveCall(9), "stale release");
        VoiceRecorder.releaseCall(8);
    }

    private static void routing() {
        require(!StencilNotifications.quietAgentAlerts(), "cold push inherited an old call");
        StencilNotifications.routeAgentAlerts(true);
        require(StencilNotifications.quietAgentAlerts(), "push audible alongside private cues");
        StencilNotifications.routeAgentAlerts(false);
        require(!StencilNotifications.quietAgentAlerts(), "push stayed silent after call");

        require(CarlyCallAudio.personal(AudioDeviceInfo.TYPE_BLE_HEADSET), "LE headset");
        require(CarlyCallAudio.personal(AudioDeviceInfo.TYPE_BLUETOOTH_SCO), "SCO");
        require(CarlyCallAudio.personal(AudioDeviceInfo.TYPE_WIRED_HEADPHONES), "wired headphones");
        require(CarlyCallAudio.personal(AudioDeviceInfo.TYPE_WIRED_HEADSET), "wired headset");
        require(CarlyCallAudio.personal(AudioDeviceInfo.TYPE_USB_HEADSET), "USB headset");
        require(CarlyCallAudio.routePriority(AudioDeviceInfo.TYPE_WIRED_HEADSET)
                > CarlyCallAudio.routePriority(AudioDeviceInfo.TYPE_BLE_HEADSET), "wired > BLE");
        require(CarlyCallAudio.routePriority(AudioDeviceInfo.TYPE_BLE_HEADSET)
                > CarlyCallAudio.routePriority(AudioDeviceInfo.TYPE_BLUETOOTH_SCO), "BLE > SCO");
        for (int type : new int[] { AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
                AudioDeviceInfo.TYPE_BUILTIN_EARPIECE, AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
                AudioDeviceInfo.TYPE_BLE_SPEAKER, AudioDeviceInfo.TYPE_BLE_BROADCAST,
                AudioDeviceInfo.TYPE_USB_DEVICE, AudioDeviceInfo.TYPE_UNKNOWN }) {
            require(!CarlyCallAudio.personal(type), "non-personal route " + type);
            require(CarlyCallAudio.routePriority(type) == 0, "non-personal priority " + type);
        }

        // BT oscillation cooldown: dropping off BT within 2 s triggers 3 s per-device cooldown.
        final long[] now = new long[] {1000L};
        CarlyCallAudio.RouteCooldown cooldown = new CarlyCallAudio.RouteCooldown(() -> now[0]);
        cooldown.noteSet(42, AudioDeviceInfo.TYPE_BLUETOOTH_SCO);
        now[0] += 1500L; // dropped within 2 s window
        cooldown.onDeviceChanged(false, 1);
        require(cooldown.isInCooldown(42), "BT device in 3 s cooldown after rapid drop");
        require(!cooldown.isInCooldown(99), "other device not affected by cooldown");
        now[0] += 2999L;
        require(cooldown.isInCooldown(42), "cooldown active at 2999 ms");
        now[0] += 1L;
        require(!cooldown.isInCooldown(42), "cooldown expires after 3000 ms");

        // Stable BT connection (> 2 s) dropping does not enter cooldown.
        cooldown.noteSet(42, AudioDeviceInfo.TYPE_BLE_HEADSET);
        now[0] += 2500L;
        cooldown.onDeviceChanged(false, 1);
        require(!cooldown.isInCooldown(42), "no cooldown after stable BT drop (> 2 s)");

        // Wired devices never trigger BT cooldown.
        cooldown.noteSet(7, AudioDeviceInfo.TYPE_WIRED_HEADSET);
        now[0] += 100L;
        cooldown.onDeviceChanged(false, 1);
        require(!cooldown.isInCooldown(7), "wired device does not trigger BT cooldown");
    }

    private static void telegramNotices() {
        // Default inactive gate: notices rejected and epoch unchanged until activated.
        require(!TelegramNoticeService.isActive(), "telegram listener inactive by default");
        long epoch0 = TelegramNoticeService.epoch();
        require(!TelegramNoticeService.recordNotice("k-inactive", "Alice", "secret", 10L),
                "inactive gate blocks recordNotice");
        require(TelegramNoticeService.epoch() == epoch0, "inactive recordNotice keeps epoch");
        require("[]".equals(TelegramNoticeService.noticesJson()), "inactive notices stay empty");

        // Activate via telegram_active control even when no call is active.
        CarlyCallService.control(null, "telegram_active", 1, "");
        require(TelegramNoticeService.isActive(), "telegram_active=1 activates listener");

        long epochBeforeClear = TelegramNoticeService.epoch();
        TelegramNoticeService.clear();
        require(TelegramNoticeService.epoch() == epochBeforeClear + 1, "clear bumps epoch");
        require("[]".equals(TelegramNoticeService.noticesJson()), "empty telegram notices");

        // Strict package allowlist
        for (String allowed : new String[] {
                "com.radolyn.ayugram",
                "org.telegram.messenger",
                "org.telegram.messenger.web",
                "org.telegram.plus",
                "tw.nekomimi.nekogram"
        }) {
            require(TelegramNoticeService.isAllowedPackage(allowed), "allowed: " + allowed);
        }
        for (String denied : new String[] {
                null, "", "com.whatsapp", "com.android.systemui",
                "com.radolyn.ayugram.fake", "so.stencil.tern"
        }) {
            require(!TelegramNoticeService.isAllowedPackage(denied), "denied: " + denied);
        }

        // Ignored flags
        require(TelegramNoticeService.isIgnoredFlags(Notification.FLAG_GROUP_SUMMARY), "group summary");
        require(TelegramNoticeService.isIgnoredFlags(Notification.FLAG_ONGOING_EVENT), "ongoing event");
        require(!TelegramNoticeService.isIgnoredFlags(Notification.FLAG_AUTO_CANCEL), "normal notice");

        // Clamping, whitespace normalization, and UTF-16 emoji surrogate boundary safety
        String longSender = "A\n\t  " + repeat('x', 80);
        String clampedSender = TelegramNoticeService.clamp(longSender, TelegramNoticeService.MAX_SENDER_CHARS);
        require(clampedSender.length() == 48 && clampedSender.startsWith("A xxx"),
                "sender clamped & normalized: " + clampedSender);
        String longPreview = repeat('y', 220);
        require(TelegramNoticeService.clamp(longPreview, TelegramNoticeService.MAX_PREVIEW_CHARS).length() == 160,
                "preview clamped to 160");
        require("abc".equals(TelegramNoticeService.clamp("abc\uD83D\uDE00", 4)),
                "clamp trims trailing split high surrogate");
        require("ab".equals(TelegramNoticeService.clamp("ab \uD83D\uDE00", 4)),
                "clamp trims split high surrogate and preceding space");
        require("".equals(TelegramNoticeService.clamp("\uD83D\uDE00", 1)),
                "clamp of single emoji at maxChars=1 yields empty string");
        require("ab\uD83D\uDE00".equals(TelegramNoticeService.clamp("ab\uD83D\uDE00", 4)),
                "clamp preserves complete surrogate pair that fits");
        String emojiBoundary = repeat('z', 47) + "\uD83D\uDE00";
        String clampedEmoji = TelegramNoticeService.clamp(emojiBoundary, TelegramNoticeService.MAX_SENDER_CHARS);
        require(clampedEmoji.length() == 47
                && !Character.isHighSurrogate(clampedEmoji.charAt(clampedEmoji.length() - 1)),
                "48-char boundary never leaves dangling high surrogate");

        // Deterministic SHA-256 hex prefix (never raw key)
        String id1 = TelegramNoticeService.sha256HexPrefix("0|com.radolyn.ayugram|123|null|10001");
        String id2 = TelegramNoticeService.sha256HexPrefix("0|com.radolyn.ayugram|123|null|10001");
        require(id1.length() == 16 && id1.equals(id2) && id1.matches("[0-9a-f]{16}"),
                "sha256 hex prefix: " + id1);

        // Dedup, ordering, bounded max 12, epoch tracking, remove, clear
        long ep = TelegramNoticeService.epoch();
        require(!TelegramNoticeService.recordNotice("k0", "   ", "\n", 10L), "blank notice ignored");
        require(TelegramNoticeService.epoch() == ep, "ignored blank notice keeps epoch");
        for (int i = 1; i <= 14; i++) {
            require(TelegramNoticeService.recordNotice("key-" + i, "User " + i, "Msg " + i, i * 100L),
                    "record " + i);
            require(TelegramNoticeService.epoch() == ep + i, "record bumps epoch " + i);
        }
        ep = TelegramNoticeService.epoch();
        String json14 = TelegramNoticeService.noticesJson();
        require(!json14.contains("\"User 1\"") && !json14.contains("\"User 2\""),
                "evicted oldest beyond 12");
        require(json14.contains("\"User 3\"") && json14.contains("\"User 14\""),
                "retained newest 12");
        // Updating existing key moves it to front with updated text & timestamp
        require(TelegramNoticeService.recordNotice("key-3", "User 3", "Updated \"hi\"", 9999L),
                "update existing key");
        require(TelegramNoticeService.epoch() == ep + 1, "update bumps epoch");
        ep = TelegramNoticeService.epoch();
        String updated = TelegramNoticeService.noticesJson();
        require(updated.startsWith("[{\"id\":\"" + TelegramNoticeService.sha256HexPrefix("key-3")
                + "\",\"sender\":\"User 3\",\"preview\":\"Updated \\\"hi\\\"\",\"timeMs\":9999}"),
                "updated entry moved to front: " + updated);
        require(TelegramNoticeService.removeNotice("key-3"), "remove existing key");
        require(TelegramNoticeService.epoch() == ep + 1, "remove bumps epoch");
        ep = TelegramNoticeService.epoch();
        require(!TelegramNoticeService.removeNotice("key-3"), "duplicate remove returns false");
        require(TelegramNoticeService.epoch() == ep, "no-op remove keeps epoch");
        require(!TelegramNoticeService.noticesJson().contains("\"User 3\""), "removed from JSON");

        // clear_telegram control clears RAM buffer and bumps epoch even without an active call
        CarlyCallService.control(null, "clear_telegram", 0, "");
        require("[]".equals(TelegramNoticeService.noticesJson()), "clear_telegram wiped buffer");
        require(TelegramNoticeService.epoch() == ep + 1, "clear_telegram bumps epoch");

        // telegram_active=0 deactivates listener, wipes buffer, bumps epoch, and blocks new notices
        require(TelegramNoticeService.recordNotice("key-live", "Bob", "Ping", 10000L), "record before off");
        ep = TelegramNoticeService.epoch();
        CarlyCallService.control(null, "telegram_active", 0, "");
        require(!TelegramNoticeService.isActive(), "telegram_active=0 deactivates listener");
        require("[]".equals(TelegramNoticeService.noticesJson()), "telegram_active=0 wipes buffer");
        require(TelegramNoticeService.epoch() == ep + 1, "telegram_active=0 bumps epoch");
        ep = TelegramNoticeService.epoch();
        require(!TelegramNoticeService.recordNotice("key-after-off", "Bob", "Ignored", 10001L),
                "recordNotice blocked after telegram_active=0");
        require(TelegramNoticeService.epoch() == ep, "blocked notice does not bump epoch");

        // Enabled notification listener setting matching
        require(TelegramNoticeService.isEnabledInSetting(
                "com.other/.Svc:so.stencil.tern/so.stencil.platform.TelegramNoticeService",
                "so.stencil.tern"), "full component match");
        require(TelegramNoticeService.isEnabledInSetting(
                "so.stencil.tern/.TelegramNoticeService",
                "so.stencil.tern"), "short component match");
        require(!TelegramNoticeService.isEnabledInSetting(
                "so.stencil.tern/so.stencil.platform.TelegramNoticeServiceExtra",
                "so.stencil.tern"), "no prefix false positive");
        require(!TelegramNoticeService.isEnabledInSetting(null, "so.stencil.tern"), "null setting");
    }

    private static String repeat(char c, int count) {
        char[] arr = new char[count];
        Arrays.fill(arr, c);
        return new String(arr);
    }

    public static void main(String[] args) throws Exception {
        captureRing();
        playbackBufferAndFlush();
        rmsAndStatusJson();
        ownership();
        routing();
        telegramNotices();
    }
}
