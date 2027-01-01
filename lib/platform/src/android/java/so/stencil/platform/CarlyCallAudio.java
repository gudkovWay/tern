package so.stencil.platform;

import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioDeviceCallback;
import android.media.AudioDeviceInfo;
import android.media.AudioFocusRequest;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioTrack;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.os.SystemClock;
import java.util.Arrays;
import java.util.HashMap;
import java.util.List;
import java.util.function.Consumer;

/**
 * Full-duplex 48 kHz voice-call audio routing and low-latency streaming playback.
 *
 * Works across Android 10-17+ (minSdkVersion 28): prefers Bluetooth SCO/BLE or
 * wired/USB headsets when connected, enforces strict private-playback gating
 * (flushing and halting AudioTrack immediately if headset disconnects unless
 * explicit speaker override is enabled), and never auto-unmutes on reconnect.
 */
final class CarlyCallAudio {
    static final int SAMPLE_RATE = 48000;
    static final int FRAME_SAMPLES = 960; // 20 ms at 48 kHz
    static final int FRAME_BYTES = FRAME_SAMPLES * 2; // 1920 bytes PCM16LE
    static final int MAX_PLAYBACK_FRAMES = 16; // 320 ms
    static final int PREBUFFER_FRAMES = 2; // 40 ms pre-buffer before AudioTrack.play()
    static final long SPEAKING_WINDOW_MS = 250L;
    static final long BT_DROP_WINDOW_MS = 2000L;
    static final long BT_COOLDOWN_MS = 3000L;

    interface Clock {
        long nowMs();
    }

    /** Bounded circular queue of PCM frames that drops the oldest frame on overflow. */
    static final class FrameRing {
        private final byte[][] slots;
        private int head;
        private int tail;
        private int size;
        private long dropped;

        FrameRing(int capacity) {
            if (capacity <= 0) throw new IllegalArgumentException("capacity <= 0");
            this.slots = new byte[capacity][];
        }

        synchronized void offer(byte[] src, int offset, int length) {
            if (src == null || length <= 0) return;
            byte[] copy = Arrays.copyOfRange(src, offset, offset + length);
            if (size == slots.length) {
                if (slots[head] != null) Arrays.fill(slots[head], (byte) 0);
                slots[head] = null;
                head = (head + 1) % slots.length;
                size--;
                dropped++;
            }
            slots[tail] = copy;
            tail = (tail + 1) % slots.length;
            size++;
        }

        synchronized byte[] poll() {
            if (size == 0) return null;
            byte[] frame = slots[head];
            slots[head] = null;
            head = (head + 1) % slots.length;
            size--;
            return frame;
        }

        synchronized byte[] drainConcatenated() {
            if (size == 0) return null;
            int total = 0;
            for (int i = 0; i < size; i++) {
                total += slots[(head + i) % slots.length].length;
            }
            byte[] out = new byte[total];
            int pos = 0;
            for (int i = 0; i < size; i++) {
                int idx = (head + i) % slots.length;
                byte[] frame = slots[idx];
                System.arraycopy(frame, 0, out, pos, frame.length);
                pos += frame.length;
                Arrays.fill(frame, (byte) 0);
                slots[idx] = null;
            }
            head = 0;
            tail = 0;
            size = 0;
            return out;
        }

        synchronized void clear() {
            for (int i = 0; i < size; i++) {
                int idx = (head + i) % slots.length;
                if (slots[idx] != null) {
                    Arrays.fill(slots[idx], (byte) 0);
                    slots[idx] = null;
                }
            }
            head = 0;
            tail = 0;
            size = 0;
        }

        synchronized int size() {
            return size;
        }

        synchronized boolean isEmpty() {
            return size == 0;
        }

        synchronized long dropped() {
            return dropped;
        }
    }

    static final class PlaybackItem {
        final byte[] pcm;
        final long generation;

        PlaybackItem(byte[] pcm, long generation) {
            this.pcm = pcm;
            this.generation = generation;
        }
    }

    /** Bounded playback queue with 40 ms pre-buffer, 250 ms speaking window, and barge-in flush. */
    static final class PlaybackBuffer {
        private final FrameRing ring;
        private final Clock clock;
        private long lastActiveMs;
        private long flushGeneration;
        private boolean primed;
        private boolean flushRequested;
        private boolean closed;

        PlaybackBuffer(int maxFrames, Clock clock) {
            this.ring = new FrameRing(maxFrames);
            this.clock = clock;
        }

        synchronized boolean write(byte[] pcm) {
            if (closed || pcm == null || pcm.length < 2) return false;
            boolean wasSpeaking = isSpeakingLocked();
            int len = pcm.length & ~1; // PCM16LE: even byte count
            for (int offset = 0; offset < len; offset += FRAME_BYTES) {
                int chunk = Math.min(FRAME_BYTES, len - offset);
                ring.offer(pcm, offset, chunk);
            }
            if (!primed && ring.size() >= PREBUFFER_FRAMES) {
                primed = true;
            }
            lastActiveMs = clock.nowMs();
            notifyAll();
            return !wasSpeaking;
        }

        synchronized boolean flush() {
            boolean wasSpeaking = isSpeakingLocked();
            ring.clear();
            flushGeneration++;
            primed = false;
            flushRequested = true;
            lastActiveMs = 0L;
            notifyAll();
            return wasSpeaking;
        }

        synchronized boolean consumeFlush() {
            if (!flushRequested) return false;
            flushRequested = false;
            return true;
        }

        synchronized boolean isPrimed() {
            return primed;
        }

        synchronized boolean expireStaleUnprimed() {
            if (closed || primed || ring.isEmpty()) return false;
            long delta = clock.nowMs() - lastActiveMs;
            if (delta < 0L || delta > SPEAKING_WINDOW_MS) {
                ring.clear();
                lastActiveMs = 0L;
                return true;
            }
            return false;
        }

        synchronized boolean markIdleIfSilent() {
            if (closed) return true;
            if (!ring.isEmpty()) return false;
            if (isSpeakingLocked()) return false;
            primed = false;
            lastActiveMs = 0L;
            return true;
        }

        synchronized long idleWaitMs() {
            if (closed || flushRequested) return 0L;
            if (primed && !ring.isEmpty()) return 0L;
            if (ring.isEmpty() && lastActiveMs <= 0L) return 0L;
            if (lastActiveMs <= 0L) return SPEAKING_WINDOW_MS + 1L;
            long delta = clock.nowMs() - lastActiveMs;
            if (delta < 0L || delta > SPEAKING_WINDOW_MS) return 1L;
            return (SPEAKING_WINDOW_MS + 1L) - delta;
        }

        synchronized void waitForSpaceOrChange(long expectedGeneration, long waitMs)
                throws InterruptedException {
            if (closed || flushRequested || flushGeneration != expectedGeneration) return;
            wait(waitMs);
        }

        synchronized void close() {
            closed = true;
            ring.clear();
            flushGeneration++;
            primed = false;
            flushRequested = true;
            lastActiveMs = 0L;
            notifyAll();
        }

        synchronized PlaybackItem pollNext(long waitTimeoutMs) throws InterruptedException {
            if (closed || flushRequested) return null;
            if (!primed && ring.size() >= PREBUFFER_FRAMES) {
                primed = true;
            }
            while (!closed && !flushRequested && (ring.isEmpty() || !primed)) {
                if (waitTimeoutMs > 0L) {
                    long deadline = System.nanoTime() + waitTimeoutMs * 1_000_000L;
                    long remMs = waitTimeoutMs;
                    while (!closed && !flushRequested
                            && (ring.isEmpty() || !primed) && remMs > 0L) {
                        wait(remMs);
                        if (!primed && ring.size() >= PREBUFFER_FRAMES) {
                            primed = true;
                            break;
                        }
                        long leftNs = deadline - System.nanoTime();
                        remMs = (leftNs + 999_999L) / 1_000_000L;
                    }
                    if (closed || flushRequested || ring.isEmpty() || !primed) {
                        return null;
                    }
                    break;
                } else {
                    if (!ring.isEmpty() && !primed) {
                        // A single unprimed frame arrived while idle: return null so the
                        // playback loop switches to a bounded wait instead of parking forever.
                        return null;
                    }
                    wait();
                    if (!primed && ring.size() >= PREBUFFER_FRAMES) {
                        primed = true;
                    }
                }
            }
            if (closed || flushRequested) return null;
            byte[] frame = ring.poll();
            if (frame == null) return null;
            lastActiveMs = clock.nowMs();
            return new PlaybackItem(frame, flushGeneration);
        }

        synchronized long generation() {
            return flushGeneration;
        }

        synchronized int queuedFrames() {
            return ring.size();
        }

        synchronized long droppedFrames() {
            return ring.dropped();
        }

        synchronized boolean isSpeaking() {
            return isSpeakingLocked();
        }

        private boolean isSpeakingLocked() {
            if (closed) return false;
            if (!ring.isEmpty()) return true;
            if (lastActiveMs <= 0L) return false;
            long delta = clock.nowMs() - lastActiveMs;
            return delta >= 0L && delta <= SPEAKING_WINDOW_MS;
        }
    }

    /** Per-device BT cooldown preventing unbounded oscillation when SCO/BLE drops immediately. */
    static final class RouteCooldown {
        private final Clock clock;
        private final HashMap<Integer, Long> cooldownUntil = new HashMap<Integer, Long>();
        private int lastBtDeviceId = -1;
        private long lastBtSetAtMs;

        RouteCooldown(Clock clock) {
            this.clock = clock;
        }

        synchronized void noteSet(int deviceId, int deviceType) {
            if (isBluetooth(deviceType)) {
                lastBtDeviceId = deviceId;
                lastBtSetAtMs = clock.nowMs();
            } else {
                lastBtDeviceId = -1;
                lastBtSetAtMs = 0L;
            }
        }

        synchronized void onDeviceChanged(boolean nowPersonal, int currentId) {
            if (lastBtDeviceId < 0) return;
            if (!nowPersonal) {
                long now = clock.nowMs();
                long elapsed = now - lastBtSetAtMs;
                if (elapsed >= 0L && elapsed <= BT_DROP_WINDOW_MS) {
                    cooldownUntil.put(lastBtDeviceId, now + BT_COOLDOWN_MS);
                }
                lastBtDeviceId = -1;
                lastBtSetAtMs = 0L;
            } else if (currentId != lastBtDeviceId) {
                lastBtDeviceId = -1;
                lastBtSetAtMs = 0L;
            }
        }

        synchronized long retryDelayMs(int deviceId) {
            Long until = cooldownUntil.get(deviceId);
            if (until == null) return 0L;
            long remaining = until - clock.nowMs();
            if (remaining > 0L) return remaining;
            cooldownUntil.remove(deviceId);
            return 0L;
        }

        boolean isInCooldown(int deviceId) {
            return retryDelayMs(deviceId) > 0L;
        }

        synchronized void clear() {
            cooldownUntil.clear();
            lastBtDeviceId = -1;
            lastBtSetAtMs = 0L;
        }
    }

    /** RFC 8259 JSON string quoting without depending on android.jar org.json stubs. */
    static String quoteJson(String value) {
        if (value == null) return "null";
        StringBuilder sb = new StringBuilder(value.length() + 2);
        sb.append('"');
        for (int i = 0; i < value.length(); i++) {
            char c = value.charAt(i);
            switch (c) {
                case '"': sb.append("\\\""); break;
                case '\\': sb.append("\\\\"); break;
                case '\b': sb.append("\\b"); break;
                case '\f': sb.append("\\f"); break;
                case '\n': sb.append("\\n"); break;
                case '\r': sb.append("\\r"); break;
                case '\t': sb.append("\\t"); break;
                default:
                    if (c < 0x20) {
                        sb.append(String.format("\\u%04x", (int) c));
                    } else if (Character.isHighSurrogate(c)) {
                        if (i + 1 < value.length() && Character.isLowSurrogate(value.charAt(i + 1))) {
                            sb.append(c);
                            sb.append(value.charAt(++i));
                        } else {
                            sb.append('\uFFFD');
                        }
                    } else if (Character.isLowSurrogate(c)) {
                        sb.append('\uFFFD');
                    } else {
                        sb.append(c);
                    }
                    break;
            }
        }
        sb.append('"');
        return sb.toString();
    }

    private final Handler main = new Handler(Looper.getMainLooper());
    private final Context context;
    private final AudioManager manager;
    private final Consumer<String> end;
    private final Consumer<String> report;
    private final PlaybackBuffer playback =
            new PlaybackBuffer(MAX_PLAYBACK_FRAMES, SystemClock::elapsedRealtime);
    private final RouteCooldown routeCooldown = new RouteCooldown(SystemClock::elapsedRealtime);
    private final Runnable retryRoute = this::updateRoute;
    private int pendingDevice = -1;
    private long pendingUntil;
    private final Object trackLock = new Object();

    private AudioFocusRequest focus;
    private Runnable clearRoute;
    private AudioTrack track;
    private Thread playbackThread;
    private boolean pinnedPersonal;
    private boolean scoStarted;
    private volatile boolean headset;
    private volatile boolean speakerOverride;
    private volatile boolean headsetDropped;
    private volatile boolean closed;

    CarlyCallAudio(Context context, Consumer<String> end, Consumer<String> report) {
        this.context = context;
        this.manager = context.getSystemService(AudioManager.class);
        this.end = end;
        this.report = report;
    }

    static boolean isBluetooth(int type) {
        return type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO
                || type == AudioDeviceInfo.TYPE_BLE_HEADSET;
    }

    static boolean personal(int type) {
        return type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES
                || type == AudioDeviceInfo.TYPE_WIRED_HEADSET
                || type == AudioDeviceInfo.TYPE_USB_HEADSET
                || type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO
                || type == AudioDeviceInfo.TYPE_BLE_HEADSET;
    }

    static boolean isBuiltInSpeakerOrEarpiece(int type) {
        return type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER
                || type == AudioDeviceInfo.TYPE_BUILTIN_EARPIECE
                || type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER_SAFE;
    }

    /**
     * Strict privacy gate for an output device type: when explicit speaker override
     * is false, ONLY personal headset/earphone routes are permitted — never built-in
     * speaker/earpiece or non-personal sinks.
     */
    static boolean isRoutedDeviceTypeAllowed(int type, boolean allowSpeakerOverride) {
        if (personal(type)) return true;
        if (!allowSpeakerOverride) return false;
        return type != AudioDeviceInfo.TYPE_UNKNOWN;
    }

    /**
     * Verifies every routed sink device type against the privacy invariant.
     * When {@code allowSpeakerOverride} is false, every device MUST be personal.
     */
    static boolean areRoutedDeviceTypesAllowed(int[] types, boolean allowSpeakerOverride) {
        if (types == null || types.length == 0) {
            return allowSpeakerOverride;
        }
        for (int type : types) {
            if (!isRoutedDeviceTypeAllowed(type, allowSpeakerOverride)) {
                return false;
            }
        }
        return true;
    }

    static int routePriority(int type) {
        switch (type) {
            case AudioDeviceInfo.TYPE_WIRED_HEADSET:
            case AudioDeviceInfo.TYPE_USB_HEADSET:
            case AudioDeviceInfo.TYPE_WIRED_HEADPHONES:
                return 3;
            case AudioDeviceInfo.TYPE_BLE_HEADSET:
                return 2;
            case AudioDeviceInfo.TYPE_BLUETOOTH_SCO:
                return 1;
            default:
                return 0;
        }
    }

    private final AudioDeviceCallback deviceCallback = new AudioDeviceCallback() {
        @Override
        public void onAudioDevicesAdded(AudioDeviceInfo[] addedDevices) {
            if (!closed) updateRoute();
        }

        @Override
        public void onAudioDevicesRemoved(AudioDeviceInfo[] removedDevices) {
            if (closed) return;
            boolean removedPersonal = false;
            if (removedDevices != null) {
                for (AudioDeviceInfo dev : removedDevices) {
                    if (dev != null && dev.isSink() && personal(dev.getType())) {
                        removedPersonal = true;
                        break;
                    }
                }
            }
            updateRoute();
            if (removedPersonal && !headset && !speakerOverride) {
                haltPlaybackForPrivacy(true);
            }
        }
    };

    private static AudioAttributes callAttributes() {
        AudioAttributes.Builder builder = new AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH);
        if (Build.VERSION.SDK_INT >= 29) {
            builder.setAllowedCapturePolicy(AudioAttributes.ALLOW_CAPTURE_BY_NONE);
        }
        return builder.build();
    }

    void open() {
        if (manager == null) {
            end.accept("Аудиосервис недоступен");
            return;
        }
        focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
                .setAudioAttributes(callAttributes())
                .setWillPauseWhenDucked(false)
                .setOnAudioFocusChangeListener(change -> {
                    if (!closed && (change == AudioManager.AUDIOFOCUS_LOSS
                            || change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT)) {
                        end.accept("Звонок прерван другим аудиоприложением");
                    }
                }, main)
                .build();
        if (manager.requestAudioFocus(focus) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
            focus = null;
            end.accept("Аудиоканал занят");
            return;
        }
        try {
            manager.setMode(AudioManager.MODE_IN_COMMUNICATION);
        } catch (RuntimeException ignored) {
        }
        setupRouting();
        startPlaybackThread();
    }

    private void setupRouting() {
        manager.registerAudioDeviceCallback(deviceCallback, main);
        if (Build.VERSION.SDK_INT >= 31) {
            final AudioManager.OnCommunicationDeviceChangedListener commListener = device -> {
                if (closed) return;
                boolean nowHeadset = device != null && personal(device.getType());
                routeCooldown.onDeviceChanged(nowHeadset, device != null ? device.getId() : -1);
                pendingDevice = -1;
                setHeadset(nowHeadset);
                if (!nowHeadset) {
                    // Check if another headset is available; if not, stay cleanly on earpiece/speaker.
                    updateRoute();
                }
            };
            try {
                manager.addOnCommunicationDeviceChangedListener(context.getMainExecutor(), commListener);
            } catch (RuntimeException ignored) {
            }
            clearRoute = () -> {
                routeCooldown.clear();
                try { manager.unregisterAudioDeviceCallback(deviceCallback); } catch (RuntimeException ignored) {}
                try { manager.removeOnCommunicationDeviceChangedListener(commListener); } catch (RuntimeException ignored) {}
                try { manager.clearCommunicationDevice(); } catch (RuntimeException ignored) {}
                try { manager.setMode(AudioManager.MODE_NORMAL); } catch (RuntimeException ignored) {}
            };
        } else {
            clearRoute = () -> {
                try { manager.unregisterAudioDeviceCallback(deviceCallback); } catch (RuntimeException ignored) {}
                stopLegacySco();
                try { manager.setSpeakerphoneOn(false); } catch (RuntimeException ignored) {}
                try { manager.setMode(AudioManager.MODE_NORMAL); } catch (RuntimeException ignored) {}
            };
        }
        updateRoute();
    }

    private void setHeadset(boolean active) {
        boolean prev = headset;
        headset = active;
        if (prev && !active) {
            // Headset disconnected during a live call: immediately flush and halt
            // AudioTrack unless explicit speaker override is enabled, and notify native.
            if (!speakerOverride) {
                haltPlaybackForPrivacy(true);
                return;
            }
            headsetDropped = true;
            StencilActivity.wakeCarlyCall();
        } else if (!prev && active) {
            // Reconnected to a personal headset: clear drop flag; NEVER auto-unmute mic.
            headsetDropped = false;
            StencilActivity.wakeCarlyCall();
        } else if (!active && !speakerOverride && playback.isSpeaking()) {
            haltPlaybackForPrivacy(false);
        }
    }

    private void haltPlaybackForPrivacy(boolean markDropped) {
        if (markDropped) {
            headsetDropped = true;
        }
        playback.flush();
        AudioTrack activeTrack;
        synchronized (trackLock) {
            activeTrack = track;
        }
        pauseAndFlushTrack(activeTrack);
        StencilActivity.wakeCarlyCall();
    }

    private boolean verifyTrackRoutePrivate(AudioTrack t) {
        if (closed || !isPrivateAudioReady()) {
            return false;
        }
        if (speakerOverride) {
            return true;
        }
        if (Build.VERSION.SDK_INT >= 31 && manager != null) {
            try {
                AudioDeviceInfo comm = manager.getCommunicationDevice();
                if (comm == null || !personal(comm.getType())) return false;
            } catch (RuntimeException ignored) {
                return false;
            }
        }
        // A stopped track can still report the previous output. Validate the
        // communication device before play(), the actual track before each write.
        if (t != null && t.getPlayState() == AudioTrack.PLAYSTATE_PLAYING) {
            try {
                if (Build.VERSION.SDK_INT >= 36) {
                    List<AudioDeviceInfo> routed = t.getRoutedDevices();
                    if (routed != null && !routed.isEmpty()) {
                        for (AudioDeviceInfo dev : routed) {
                            if (dev == null || !personal(dev.getType())) {
                                return false;
                            }
                        }
                        return true;
                    }
                }
                AudioDeviceInfo single = t.getRoutedDevice();
                return single != null && personal(single.getType());
            } catch (RuntimeException | NoSuchMethodError ignored) {
                return false;
            }
        }
        return headset;
    }

    private void updateRoute() {
        if (closed || manager == null) return;
        if (Build.VERSION.SDK_INT >= 31) {
            updateRouteApi31();
        } else {
            updateRouteLegacy();
        }
    }

    private void updateRouteApi31() {
        main.removeCallbacks(retryRoute);
        try {
            AudioDeviceInfo current = manager.getCommunicationDevice();
            List<AudioDeviceInfo> available = manager.getAvailableCommunicationDevices();
            AudioDeviceInfo preferred = null;
            int bestPriority = 0;
            long retryIn = Long.MAX_VALUE;
            for (AudioDeviceInfo device : available) {
                if (!device.isSink() || !personal(device.getType())) continue;
                long delay = routeCooldown.retryDelayMs(device.getId());
                if (delay > 0L) {
                    retryIn = Math.min(retryIn, delay);
                    continue;
                }
                if (current != null && device.getId() == current.getId()) {
                    preferred = device;
                    break;
                }
                int prio = routePriority(device.getType());
                if (prio > bestPriority) {
                    bestPriority = prio;
                    preferred = device;
                }
            }
            if (preferred != null) {
                if (current != null && current.getId() == preferred.getId()) {
                    pendingDevice = -1;
                    setHeadset(true);
                    return;
                }
                setHeadset(false);
                long now = SystemClock.elapsedRealtime();
                if (pendingDevice == preferred.getId() && now < pendingUntil) {
                    main.postDelayed(retryRoute, Math.min(500L, pendingUntil - now));
                    return;
                }
                if (pendingDevice != preferred.getId() && manager.setCommunicationDevice(preferred)) {
                    routeCooldown.noteSet(preferred.getId(), preferred.getType());
                    pinnedPersonal = true;
                    pendingDevice = preferred.getId();
                    pendingUntil = now + 30_000L;
                    // Acceptance is asynchronous. Only the callback or a read-back grants playback.
                    main.postDelayed(retryRoute, 250L);
                    return;
                }
            } else if (retryIn != Long.MAX_VALUE) {
                main.postDelayed(retryRoute, retryIn);
            }
            pendingDevice = -1;
            if (pinnedPersonal) {
                pinnedPersonal = false;
                manager.clearCommunicationDevice();
            }
            AudioDeviceInfo active = manager.getCommunicationDevice();
            setHeadset(active != null && personal(active.getType()));
        } catch (RuntimeException ignored) {
            // Never kill an active call on a vendor routing quirk.
            setHeadset(false);
        }
    }

    private void updateRouteLegacy() {
        try {
            boolean hasWiredOrUsb = false;
            boolean hasSco = false;
            for (AudioDeviceInfo device : manager.getDevices(AudioManager.GET_DEVICES_OUTPUTS)) {
                int type = device.getType();
                if (type == AudioDeviceInfo.TYPE_WIRED_HEADSET
                        || type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES
                        || type == AudioDeviceInfo.TYPE_USB_HEADSET) {
                    hasWiredOrUsb = true;
                } else if (type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO
                        || type == AudioDeviceInfo.TYPE_BLE_HEADSET) {
                    hasSco = true;
                }
            }
            if (hasWiredOrUsb) {
                stopLegacySco();
                manager.setSpeakerphoneOn(false);
                setHeadset(true);
            } else if (hasSco) {
                if (!scoStarted) {
                    try {
                        manager.startBluetoothSco();
                        manager.setBluetoothScoOn(true);
                        scoStarted = true;
                    } catch (RuntimeException ignored) {
                        scoStarted = false;
                    }
                }
                setHeadset(scoStarted);
            } else {
                stopLegacySco();
                manager.setSpeakerphoneOn(false);
                setHeadset(false);
            }
        } catch (RuntimeException ignored) {
            setHeadset(false);
        }
    }

    private void stopLegacySco() {
        if (!scoStarted) return;
        scoStarted = false;
        try { manager.setBluetoothScoOn(false); } catch (RuntimeException ignored) {}
        try { manager.stopBluetoothSco(); } catch (RuntimeException ignored) {}
    }

    boolean headset() {
        return !closed && headset;
    }

    boolean isPrivateAudioReady() {
        return !closed && (headset || speakerOverride);
    }

    boolean headsetDropped() {
        return !closed && headsetDropped;
    }

    boolean speakerOverride() {
        return !closed && speakerOverride;
    }

    void setSpeakerOverride(boolean allow) {
        if (closed) return;
        boolean prev = speakerOverride;
        speakerOverride = allow;
        if (prev == allow) return;
        if (!allow && !headset) {
            haltPlaybackForPrivacy(false);
            return;
        }
        if (Build.VERSION.SDK_INT < 31 && manager != null && !headset) {
            try { manager.setSpeakerphoneOn(allow); } catch (RuntimeException ignored) {}
        }
        StencilActivity.wakeCarlyCall();
    }

    boolean isSpeaking() {
        return !closed && playback.isSpeaking();
    }

    void writePlayback(byte[] pcm) {
        if (closed || !isPrivateAudioReady()) return;
        if (playback.write(pcm)) {
            StencilActivity.wakeCarlyCall();
        }
    }

    void flush() {
        boolean wasSpeaking = playback.flush();
        if (wasSpeaking) {
            StencilActivity.wakeCarlyCall();
        }
    }

    private AudioTrack buildTrack(boolean lowLatency) {
        int minBuf = AudioTrack.getMinBufferSize(
                SAMPLE_RATE,
                AudioFormat.CHANNEL_OUT_MONO,
                AudioFormat.ENCODING_PCM_16BIT);
        if (minBuf <= 0) return null;
        int bufSize = Math.max(minBuf, FRAME_BYTES * 4);
        AudioFormat format = new AudioFormat.Builder()
                .setSampleRate(SAMPLE_RATE)
                .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .build();
        AudioTrack.Builder builder = new AudioTrack.Builder()
                .setAudioAttributes(callAttributes())
                .setAudioFormat(format)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setBufferSizeInBytes(bufSize);
        if (Build.VERSION.SDK_INT >= 26) {
            builder.setPerformanceMode(lowLatency
                    ? AudioTrack.PERFORMANCE_MODE_LOW_LATENCY
                    : AudioTrack.PERFORMANCE_MODE_NONE);
        }
        AudioTrack built = builder.build();
        if (built.getState() != AudioTrack.STATE_INITIALIZED) {
            built.release();
            return null;
        }
        return built;
    }

    private AudioTrack openTrack() {
        AudioTrack built = null;
        try {
            built = buildTrack(true);
        } catch (RuntimeException ignored) {
        }
        if (built == null) {
            try {
                built = buildTrack(false);
            } catch (RuntimeException ignored) {
            }
        }
        return built;
    }

    private void startPlaybackThread() {
        Thread t = new Thread(this::playbackLoop, "tern-carly-playback");
        playbackThread = t;
        t.start();
    }

    private void playbackLoop() {
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO);
        } catch (RuntimeException ignored) {
        }
        AudioTrack localTrack = openTrack();
        synchronized (trackLock) {
            if (closed) {
                releaseTrackQuietly(localTrack);
                return;
            }
            track = localTrack;
        }
        if (localTrack == null) {
            report.accept("Не удалось открыть аудиовыход");
            return;
        }
        boolean speakingNotified = false;
        boolean trackPlaying = false;
        long writtenBytes = 0;
        long playStarts = 0;
        try {
            while (!closed) {
                if (playback.consumeFlush()) {
                    if (trackPlaying) {
                        pauseAndFlushTrack(localTrack);
                        trackPlaying = false;
                    }
                    if (speakingNotified && !playback.isSpeaking()) {
                        speakingNotified = false;
                        StencilActivity.wakeCarlyCall();
                    }
                }

                long waitMs = (trackPlaying || speakingNotified || playback.queuedFrames() > 0)
                        ? playback.idleWaitMs()
                        : 0L;
                PlaybackItem item = playback.pollNext(waitMs);
                if (closed) break;

                if (playback.consumeFlush()) {
                    if (trackPlaying) {
                        pauseAndFlushTrack(localTrack);
                        trackPlaying = false;
                    }
                    if (speakingNotified && !playback.isSpeaking()) {
                        speakingNotified = false;
                        StencilActivity.wakeCarlyCall();
                    }
                    if (item != null) {
                        Arrays.fill(item.pcm, (byte) 0);
                    }
                    continue;
                }

                if (item == null) {
                    if (playback.expireStaleUnprimed()) {
                        if (speakingNotified && !playback.isSpeaking()) {
                            speakingNotified = false;
                            StencilActivity.wakeCarlyCall();
                        }
                    }
                    if (playback.markIdleIfSilent()) {
                        if (trackPlaying) {
                            pauseAndFlushTrack(localTrack);
                            trackPlaying = false;
                        }
                        if (speakingNotified) {
                            speakingNotified = false;
                            StencilActivity.wakeCarlyCall();
                        }
                    }
                    continue;
                }

                try {
                    if (item.generation != playback.generation()) continue;
                    if (!verifyTrackRoutePrivate(localTrack)) {
                        if (trackPlaying) {
                            pauseAndFlushTrack(localTrack);
                            trackPlaying = false;
                        }
                        playback.flush();
                        if (headset && !speakerOverride) {
                            headset = false;
                            headsetDropped = true;
                            main.postDelayed(retryRoute, 500L);
                        }
                        if (speakingNotified) {
                            speakingNotified = false;
                        }
                        StencilActivity.wakeCarlyCall();
                        continue;
                    }
                    speakingNotified = true;
                    if (!trackPlaying) {
                        localTrack.play();
                        trackPlaying = true;
                        playStarts++;
                        // Some devices publish the route a few callbacks after play().
                        // Do not submit any PCM until AudioFlinger confirms a private sink.
                        for (int retry = 0; retry < 20 && !closed && headset
                                && item.generation == playback.generation()
                                && !verifyTrackRoutePrivate(localTrack); retry++) {
                            Thread.sleep(5L);
                        }
                        if (!verifyTrackRoutePrivate(localTrack)) {
                            pauseAndFlushTrack(localTrack);
                            trackPlaying = false;
                            playback.flush();
                            if (headset && !speakerOverride) {
                                headset = false;
                                headsetDropped = true;
                                main.postDelayed(retryRoute, 500L);
                            }
                            speakingNotified = false;
                            StencilActivity.wakeCarlyCall();
                            continue;
                        }
                    }
                    int offset = 0;
                    int stallWaits = 0;
                    while (!closed && offset < item.pcm.length
                            && item.generation == playback.generation()) {
                        if (!verifyTrackRoutePrivate(localTrack)) {
                            pauseAndFlushTrack(localTrack);
                            trackPlaying = false;
                            playback.flush();
                            if (headset && !speakerOverride) {
                                headset = false;
                                headsetDropped = true;
                                main.postDelayed(retryRoute, 500L);
                            }
                            speakingNotified = false;
                            StencilActivity.wakeCarlyCall();
                            break;
                        }
                        int wrote = localTrack.write(
                                item.pcm, offset, item.pcm.length - offset,
                                AudioTrack.WRITE_NON_BLOCKING);
                        if (wrote == AudioTrack.ERROR_DEAD_OBJECT) {
                            // Reroute (e.g. BT headset hot-swap) can invalidate an active track; recreate cleanly.
                            localTrack = recreateTrack(localTrack);
                            trackPlaying = false;
                            if (localTrack == null) return;
                            break;
                        }
                        if (wrote < 0) break;
                        if (wrote == 0) {
                            if (++stallWaits > 100) {
                                localTrack = recreateTrack(localTrack);
                                trackPlaying = false;
                                if (localTrack == null) return;
                                break;
                            }
                            playback.waitForSpaceOrChange(item.generation, 5L);
                            continue;
                        }
                        stallWaits = 0;
                        offset += wrote;
                        writtenBytes += wrote;
                    }
                } catch (IllegalStateException ignored) {
                    // Concurrent reroute or close can interrupt an in-flight write.
                    trackPlaying = false;
                } finally {
                    Arrays.fill(item.pcm, (byte) 0);
                }
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        } finally {
            try {
                android.util.Log.i("CarlyAudio", "starts=" + playStarts + " bytes=" + writtenBytes
                        + " playbackHead=" + (localTrack == null ? -1 : localTrack.getPlaybackHeadPosition()));
            } catch (RuntimeException ignored) {}
            synchronized (trackLock) {
                if (track == localTrack) track = null;
            }
            releaseTrackQuietly(localTrack);
        }
    }

    private AudioTrack recreateTrack(AudioTrack dead) {
        releaseTrackQuietly(dead);
        if (closed) return null;
        AudioTrack fresh = openTrack();
        synchronized (trackLock) {
            if (closed) {
                releaseTrackQuietly(fresh);
                return null;
            }
            track = fresh;
        }
        return fresh;
    }

    private static void pauseAndFlushTrack(AudioTrack t) {
        if (t == null) return;
        try { t.pause(); } catch (RuntimeException ignored) {}
        try { t.flush(); } catch (RuntimeException ignored) {}
    }

    private static void releaseTrackQuietly(AudioTrack t) {
        if (t == null) return;
        try { t.pause(); } catch (RuntimeException ignored) {}
        try { t.flush(); } catch (RuntimeException ignored) {}
        try { t.release(); } catch (RuntimeException ignored) {}
    }

    void close() {
        closed = true;
        main.removeCallbacks(retryRoute);
        playback.close();
        Thread t = playbackThread;
        playbackThread = null;
        if (t != null && t != Thread.currentThread()) {
            t.interrupt();
            try {
                t.join(500);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
        }
        AudioTrack activeTrack;
        synchronized (trackLock) {
            activeTrack = track;
            track = null;
        }
        releaseTrackQuietly(activeTrack);
        if (clearRoute != null) {
            Runnable cleanup = clearRoute;
            clearRoute = null;
            cleanup.run();
        }
        if (focus != null && manager != null) {
            try {
                manager.abandonAudioFocusRequest(focus);
            } catch (RuntimeException ignored) {
            }
            focus = null;
        }
    }
}
