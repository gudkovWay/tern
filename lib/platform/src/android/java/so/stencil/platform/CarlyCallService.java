package so.stencil.platform;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioRecordingConfiguration;
import android.media.MediaRecorder;
import android.media.audiofx.AcousticEchoCanceler;
import android.media.audiofx.AutomaticGainControl;
import android.media.audiofx.NoiseSuppressor;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import android.os.Process;
import android.os.SystemClock;
import java.util.Arrays;
import java.util.List;

/**
 * Full-duplex 48 kHz voice call foreground service.
 *
 * Keeps the microphone open continuously while the call is active (dropping frames
 * while muted for 0 ms unmute latency), attaches hardware AEC/NS/AGC when available,
 * holds PARTIAL_WAKE_LOCK for lock-screen resilience, and streams 20 ms PCM16LE
 * frames to/from Rust via bounded ring buffers.
 */
public final class CarlyCallService extends Service {
    static final int SAMPLE_RATE = CarlyCallAudio.SAMPLE_RATE;
    static final int FRAME_BYTES = CarlyCallAudio.FRAME_BYTES;
    static final int MAX_CAPTURE_FRAMES = 50; // 1.0 s at 20 ms/frame
    private static final int MAX_DEAD_OBJECT_RETRIES = 3;
    private static final long DEAD_OBJECT_RETRY_MS = 150L;
    private static final long WAKELOCK_TIMEOUT_MS = 4L * 60L * 60L * 1000L;

    private static final String CHANNEL = "tern.carly.call";
    private static final int ID = 0x43414c4c;
    private static volatile Handler mainHandler;
    private static Call current;

    private static Handler main() {
        Handler h = mainHandler;
        if (h == null) {
            h = new Handler(Looper.getMainLooper());
            mainHandler = h;
        }
        return h;
    }

    /** Computes a bounded [0, 1] perceptual RMS level from signed 16-bit LE PCM samples. */
    static float computeRmsLevel(byte[] pcm, int offset, int length) {
        if (pcm == null || length < 2 || offset < 0) return 0f;
        int end = Math.min(pcm.length, offset + length);
        int samples = (end - offset) / 2;
        if (samples <= 0) return 0f;
        double sumSq = 0.0;
        for (int i = offset; i + 1 < end; i += 2) {
            short s = (short) ((pcm[i] & 0xFF) | (pcm[i + 1] << 8));
            double norm = s / 32768.0;
            sumSq += norm * norm;
        }
        double rms = Math.sqrt(sumSq / samples);
        double scaled = Math.min(1.0, rms * 4.0);
        float level = (float) Math.pow(scaled, 0.7);
        if (!Float.isFinite(level) || level < 0f) return 0f;
        return Math.min(1f, level);
    }

    static String statusJson(
            boolean active,
            long epoch,
            boolean muted,
            boolean silenced,
            boolean headset,
            boolean speaking,
            float level,
            long capturedMs,
            String error) {
        float safeLevel = Float.isFinite(level) ? Math.max(0f, Math.min(1f, level)) : 0f;
        return "{\"active\":" + active
                + ",\"epoch\":" + epoch
                + ",\"muted\":" + muted
                + ",\"silenced\":" + silenced
                + ",\"headset\":" + headset
                + ",\"speaking\":" + speaking
                + ",\"level\":" + safeLevel
                + ",\"capturedMs\":" + capturedMs
                + ",\"error\":" + CarlyCallAudio.quoteJson(error) + "}";
    }

    static String statusJson(
            boolean active,
            long epoch,
            boolean muted,
            boolean silenced,
            boolean headset,
            boolean speaking,
            float level,
            long capturedMs,
            String error,
            boolean privateAudioReady,
            boolean headsetDropped,
            boolean speakerOverride) {
        float safeLevel = Float.isFinite(level) ? Math.max(0f, Math.min(1f, level)) : 0f;
        return "{\"active\":" + active
                + ",\"epoch\":" + epoch
                + ",\"muted\":" + muted
                + ",\"silenced\":" + silenced
                + ",\"headset\":" + headset
                + ",\"speaking\":" + speaking
                + ",\"level\":" + safeLevel
                + ",\"capturedMs\":" + capturedMs
                + ",\"error\":" + CarlyCallAudio.quoteJson(error)
                + ",\"privateAudioReady\":" + privateAudioReady
                + ",\"headsetDropped\":" + headsetDropped
                + ",\"speakerOverride\":" + speakerOverride + "}";
    }

    private static final class Call {
        final long epoch = SystemClock.elapsedRealtimeNanos();
        final CarlyCallAudio.FrameRing captureQueue =
                new CarlyCallAudio.FrameRing(MAX_CAPTURE_FRAMES);
        volatile boolean active = true;
        volatile boolean muted;
        volatile boolean silenced;
        volatile float level;
        volatile long capturedMs;
        volatile String error;
        private boolean wakePending;
        CarlyCallService service;
        volatile CarlyCallAudio output;
        PowerManager.WakeLock cpu;
        boolean workerRunning;

        String status() {
            CarlyCallAudio audio = output;
            boolean isActive = active;
            boolean isMuted = muted;
            boolean isSilenced = silenced;
            boolean hasHeadset = isActive && audio != null && audio.headset();
            boolean isSpeaking = isActive && audio != null && audio.isSpeaking();
            boolean isPrivateReady = isActive && audio != null && audio.isPrivateAudioReady();
            boolean dropped = isActive && audio != null && audio.headsetDropped();
            boolean speaker = isActive && audio != null && audio.speakerOverride();
            float currentLevel = (isActive && !isMuted && !isSilenced) ? level : 0f;
            return statusJson(
                    isActive,
                    epoch,
                    isMuted,
                    isSilenced,
                    hasHeadset,
                    isSpeaking,
                    currentLevel,
                    capturedMs,
                    error,
                    isPrivateReady,
                    dropped,
                    speaker);
        }

        void mute(boolean on) {
            synchronized (this) {
                if (!active || muted == on) return;
                muted = on;
                if (on) {
                    level = 0f;
                    synchronized (captureQueue) {
                        captureQueue.clear();
                        wakePending = false;
                    }
                }
            }
            main().post(() -> {
                if (active && service != null) service.update(this);
            });
            StencilActivity.wakeCarlyCall();
        }

        void setSilenced(boolean blocked) {
            boolean changed;
            synchronized (this) {
                if (!active || silenced == blocked) return;
                silenced = blocked;
                changed = true;
                if (blocked) {
                    level = 0f;
                    synchronized (captureQueue) {
                        captureQueue.clear();
                        wakePending = false;
                    }
                }
            }
            if (changed) {
                main().post(() -> {
                    if (active && service != null) service.update(this);
                });
                StencilActivity.wakeCarlyCall();
            }
        }

        void flushPlayback() {
            CarlyCallAudio audio = output;
            if (audio != null) audio.flush();
        }

        void setSpeakerOverride(boolean allow) {
            CarlyCallAudio audio = output;
            if (active && audio != null) audio.setSpeakerOverride(allow);
        }

        void writePlayback(byte[] pcm) {
            CarlyCallAudio audio = output;
            if (active && audio != null) audio.writePlayback(pcm);
        }

        byte[] takeFrames() {
            synchronized (captureQueue) {
                wakePending = false;
                if (!active || muted || silenced) {
                    captureQueue.clear();
                    return null;
                }
                return captureQueue.drainConcatenated();
            }
        }

        void end(String reason) {
            CarlyCallAudio audio;
            synchronized (this) {
                if (!active) return;
                active = false;
                error = reason;
                level = 0f;
                audio = output;
                synchronized (captureQueue) {
                    captureQueue.clear();
                    wakePending = false;
                }
            }
            if (audio != null) audio.flush();
            StencilActivity.wakeCarlyCall();
            main().post(() -> {
                if (service != null) service.finishCall(this);
                else if (!workerRunning) VoiceRecorder.releaseCall(epoch);
            });
        }

        private static final class CaptureSession {
            final AudioRecord mic;
            final AcousticEchoCanceler aec;
            final NoiseSuppressor ns;
            final AutomaticGainControl agc;
            final AudioManager audioManager;
            final AudioManager.AudioRecordingCallback recCallback;

            CaptureSession(
                    AudioRecord mic,
                    AcousticEchoCanceler aec,
                    NoiseSuppressor ns,
                    AutomaticGainControl agc,
                    AudioManager audioManager,
                    AudioManager.AudioRecordingCallback recCallback) {
                this.mic = mic;
                this.aec = aec;
                this.ns = ns;
                this.agc = agc;
                this.audioManager = audioManager;
                this.recCallback = recCallback;
            }

            void close() {
                if (Build.VERSION.SDK_INT >= 29 && audioManager != null && recCallback != null) {
                    try { audioManager.unregisterAudioRecordingCallback(recCallback); } catch (RuntimeException ignored) {}
                }
                if (aec != null) {
                    try { aec.release(); } catch (Throwable ignored) {}
                }
                if (ns != null) {
                    try { ns.release(); } catch (Throwable ignored) {}
                }
                if (agc != null) {
                    try { agc.release(); } catch (Throwable ignored) {}
                }
                if (mic != null) {
                    try { mic.stop(); } catch (RuntimeException ignored) {}
                    try { mic.release(); } catch (RuntimeException ignored) {}
                }
            }
        }

        private CaptureSession openCaptureSession(AudioManager audioManager) {
            AudioRecord mic = null;
            AcousticEchoCanceler aec = null;
            NoiseSuppressor ns = null;
            AutomaticGainControl agc = null;
            AudioManager.AudioRecordingCallback recCallback = null;
            try {
                int min = AudioRecord.getMinBufferSize(
                        SAMPLE_RATE,
                        AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT);
                if (min <= 0) throw new IllegalStateException("minBufferSize=" + min);
                mic = new AudioRecord(
                        MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                        SAMPLE_RATE,
                        AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT,
                        Math.max(min * 2, FRAME_BYTES * 8));
                if (mic.getState() != AudioRecord.STATE_INITIALIZED) {
                    throw new IllegalStateException("AudioRecord not initialized");
                }
                final int sessionId = mic.getAudioSessionId();
                aec = attachAec(sessionId);
                ns = attachNs(sessionId);
                agc = attachAgc(sessionId);

                if (Build.VERSION.SDK_INT >= 29 && audioManager != null) {
                    recCallback = new AudioManager.AudioRecordingCallback() {
                        @Override
                        public void onRecordingConfigChanged(List<AudioRecordingConfiguration> configs) {
                            if (!active || configs == null) return;
                            for (AudioRecordingConfiguration config : configs) {
                                if (config.getClientAudioSessionId() == sessionId) {
                                    setSilenced(config.isClientSilenced());
                                    return;
                                }
                            }
                        }
                    };
                    try {
                        audioManager.registerAudioRecordingCallback(recCallback, main());
                    } catch (RuntimeException ignored) {
                        recCallback = null;
                    }
                }

                mic.startRecording();
                if (mic.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) {
                    throw new IllegalStateException("AudioRecord failed to start");
                }
                return new CaptureSession(mic, aec, ns, agc, audioManager, recCallback);
            } catch (Throwable t) {
                new CaptureSession(mic, aec, ns, agc, audioManager, recCallback).close();
                throw t;
            }
        }

        void capture(Context appContext) {
            try {
                Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO);
            } catch (RuntimeException ignored) {
            }
            AudioManager audioManager = appContext.getSystemService(AudioManager.class);
            CaptureSession session = null;
            byte[] frame = new byte[FRAME_BYTES];
            try {
                session = openCaptureSession(audioManager);

                int tick = 0;
                int deadRetries = 0;
                while (active) {
                    int offset = 0;
                    boolean deadObject = false;
                    while (offset < frame.length && active) {
                        int n = session.mic.read(frame, offset, frame.length - offset);
                        if (n == AudioRecord.ERROR_DEAD_OBJECT) {
                            deadObject = true;
                            break;
                        }
                        if (n <= 0) {
                            if (!active) break;
                            throw new IllegalStateException("AudioRecord.read=" + n);
                        }
                        offset += n;
                    }
                    if (!active) break;
                    if (deadObject) {
                        Arrays.fill(frame, (byte) 0);
                        session.close();
                        session = null;
                        CaptureSession recovered = null;
                        while (active && deadRetries < MAX_DEAD_OBJECT_RETRIES) {
                            deadRetries++;
                            try {
                                Thread.sleep(DEAD_OBJECT_RETRY_MS);
                            } catch (InterruptedException ie) {
                                Thread.currentThread().interrupt();
                                break;
                            }
                            if (!active) break;
                            try {
                                recovered = openCaptureSession(audioManager);
                                break;
                            } catch (RuntimeException ignored) {
                                // BT/audio HAL may still be settling; retry up to 3 times.
                            }
                        }
                        if (!active) break;
                        if (recovered == null) {
                            throw new IllegalStateException("AudioRecord dead after retries");
                        }
                        session = recovered;
                        continue;
                    }
                    if (offset < frame.length) break;
                    deadRetries = 0;

                    int currentTick = tick++;
                    boolean wakeTick = (currentTick % 5 == 0);
                    if (session.recCallback == null && (currentTick % 100 == 0)) {
                        try {
                            setSilenced(VoiceRecorder.isSilenced(session.mic));
                        } catch (RuntimeException ignored) {
                        }
                    }

                    if (muted || silenced) {
                        level = 0f;
                        Arrays.fill(frame, (byte) 0);
                        continue;
                    }

                    float rms = computeRmsLevel(frame, 0, frame.length);
                    level = rms;
                    boolean shouldWake = false;
                    synchronized (captureQueue) {
                        if (!active || muted || silenced) {
                            level = 0f;
                        } else {
                            captureQueue.offer(frame, 0, frame.length);
                            capturedMs += 20L;
                            if (!wakePending || wakeTick) {
                                wakePending = true;
                                shouldWake = true;
                            }
                        }
                    }
                    if (shouldWake) {
                        StencilActivity.wakeCarlyCall();
                    }
                }
            } catch (Throwable t) {
                if (active) end("Микрофон недоступен");
            } finally {
                Arrays.fill(frame, (byte) 0);
                if (session != null) {
                    session.close();
                    session = null;
                }
                if (active) {
                    end("Микрофон недоступен");
                }
                main().post(() -> {
                    workerRunning = false;
                    if (service == null) VoiceRecorder.releaseCall(epoch);
                });
            }
        }
    }

    private static AcousticEchoCanceler attachAec(int sessionId) {
        try {
            if (AcousticEchoCanceler.isAvailable()) {
                AcousticEchoCanceler fx = AcousticEchoCanceler.create(sessionId);
                if (fx != null) {
                    fx.setEnabled(true);
                    return fx;
                }
            }
        } catch (Throwable ignored) {
        }
        return null;
    }

    private static NoiseSuppressor attachNs(int sessionId) {
        try {
            if (NoiseSuppressor.isAvailable()) {
                NoiseSuppressor fx = NoiseSuppressor.create(sessionId);
                if (fx != null) {
                    fx.setEnabled(true);
                    return fx;
                }
            }
        } catch (Throwable ignored) {
        }
        return null;
    }

    private static AutomaticGainControl attachAgc(int sessionId) {
        try {
            if (AutomaticGainControl.isAvailable()) {
                AutomaticGainControl fx = AutomaticGainControl.create(sessionId);
                if (fx != null) {
                    fx.setEnabled(true);
                    return fx;
                }
            }
        } catch (Throwable ignored) {
        }
        return null;
    }

    static synchronized String begin(Context context) {
        if (current != null && current.active) return "already_active";
        if (context == null || context.getSystemService(AudioManager.class) == null) {
            return "audio_unavailable";
        }
        Call call = new Call();
        if (!VoiceRecorder.reserveCall(call.epoch)) return "audio_unavailable";
        current = call;
        try {
            Intent start = new Intent(context, CarlyCallService.class)
                    .setAction("start")
                    .putExtra("epoch", call.epoch);
            if (context.startForegroundService(start) != null) return "ok";
        } catch (RuntimeException denied) {
            // System foreground/while-in-use restrictions always win (e.g. Android 17 background mic block).
            String clsName = denied.getClass().getSimpleName();
            if ("ForegroundServiceStartNotAllowedException".equals(clsName)
                    || denied instanceof SecurityException) {
                call.end("background_locked");
                return "background_locked";
            }
        }
        call.end("audio_unavailable");
        return "audio_unavailable";
    }

    static synchronized boolean isPrivateAudioReady() {
        Call call = current;
        return call != null && call.active && call.output != null && call.output.isPrivateAudioReady();
    }

    static synchronized boolean isHeadsetDropped() {
        Call call = current;
        return call != null && call.active && call.output != null && call.output.headsetDropped();
    }

    static synchronized boolean isCallActive() {
        Call call = current;
        return call != null && call.active;
    }

    static synchronized boolean isHeadsetConnected() {
        Call call = current;
        return call != null && call.active && call.output != null && call.output.headset();
    }

    static synchronized String status() {
        return current == null
                ? statusJson(false, 0L, false, false, false, false, 0f, 0L, null, false, false, false)
                : current.status();
    }

    static byte[] takeFrames() {
        Call call;
        synchronized (CarlyCallService.class) {
            call = current;
        }
        return call == null ? null : call.takeFrames();
    }

    static void writePlayback(byte[] pcm) {
        Call call;
        synchronized (CarlyCallService.class) {
            call = current;
        }
        if (call != null) call.writePlayback(pcm);
    }

    static void control(Context context, String action, int value, String text) {
        if ("quiet".equals(action)) {
            StencilNotifications.routeAgentAlerts(value != 0);
            return;
        }
        if ("clear_telegram".equals(action)) {
            TelegramNoticeService.clear();
            return;
        }
        if ("telegram_active".equals(action)) {
            TelegramNoticeService.setActive(context, value != 0);
            return;
        }
        Call call;
        synchronized (CarlyCallService.class) {
            call = current;
        }
        if (call == null || !call.active) return;
        if ("end".equals(action)) {
            call.end(null);
        } else if ("mute".equals(action)) {
            call.mute(value != 0);
        } else if ("flush".equals(action)) {
            call.flushPlayback();
        } else if ("speaker".equals(action)) {
            call.setSpeakerOverride(value != 0);
        }
    }

    private Call bound;

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        Call call;
        synchronized (CarlyCallService.class) {
            call = current;
        }
        if (call == null || !call.active || intent == null
                || intent.getLongExtra("epoch", 0) != call.epoch) {
            if (bound == null && (call == null || !call.active)) stopSelfResult(startId);
            return START_NOT_STICKY;
        }
        String action = intent.getAction();
        if ("end".equals(action)) {
            call.end(null);
        } else if ("mute".equals(action)) {
            call.mute(true);
        } else if ("resume".equals(action)) {
            call.mute(false);
        } else if ("start".equals(action) && call.service == null) {
            bound = call;
            call.service = this;
            try {
                NotificationChannel channel = new NotificationChannel(
                        CHANNEL, "Звонок Carly", NotificationManager.IMPORTANCE_LOW);
                channel.setSound(null, null);
                getSystemService(NotificationManager.class).createNotificationChannel(channel);
                Notification notification = notification(call);
                if (Build.VERSION.SDK_INT >= 30) {
                    startForeground(ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
                } else {
                    startForeground(ID, notification);
                }
                PowerManager pm = getSystemService(PowerManager.class);
                if (pm != null) {
                    call.cpu = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "Tern:CarlyCall");
                    call.cpu.setReferenceCounted(false);
                    call.cpu.acquire(WAKELOCK_TIMEOUT_MS);
                }
                call.output = new CarlyCallAudio(this, call::end, message -> {
                    if (call.active) {
                        call.error = message;
                        StencilActivity.wakeCarlyCall();
                    }
                });
                call.output.open();
                if (call.active) {
                    final Context appCtx = getApplicationContext();
                    call.workerRunning = true;
                    new Thread(() -> call.capture(appCtx), "tern-carly-call").start();
                }
            } catch (RuntimeException error) {
                call.end("Не удалось открыть аудиоканал");
            }
        }
        return START_NOT_STICKY;
    }

    private Notification.Action action(Call call, String action, String label) {
        Intent intent = new Intent(this, CarlyCallService.class)
                .setAction(action)
                .setData(android.net.Uri.parse("tern-call:" + call.epoch))
                .putExtra("epoch", call.epoch);
        PendingIntent pending =
                PendingIntent.getService(this, 0, intent, PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Action.Builder(null, label, pending).build();
    }

    private Notification notification(Call call) {
        Notification.Builder b = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(R.drawable.ic_notification)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setContentTitle("Carly · Звонок")
                .setContentText(call.muted
                        ? "Микрофон выключен"
                        : call.silenced ? "Микрофон недоступен" : "Микрофон включён")
                .addAction(call.muted
                        ? action(call, "resume", "Включить микрофон")
                        : action(call, "mute", "Заглушить"))
                .addAction(action(call, "end", "Отбой"));
        if (Build.VERSION.SDK_INT >= 31) {
            b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        }
        return b.build();
    }

    private void update(Call call) {
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm != null) nm.notify(ID, notification(call));
    }

    private void finishCall(Call call) {
        if (bound != call) return;
        bound = null;
        call.service = null;
        CarlyCallAudio audio = call.output;
        call.output = null;
        if (audio != null) audio.close();
        if (call.cpu != null && call.cpu.isHeld()) {
            try { call.cpu.release(); } catch (RuntimeException ignored) {}
        }
        if (!call.workerRunning) VoiceRecorder.releaseCall(call.epoch);
        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelf();
    }

    @Override
    public void onDestroy() {
        if (bound != null) {
            bound.end(null);
            finishCall(bound);
        }
        super.onDestroy();
    }
}
