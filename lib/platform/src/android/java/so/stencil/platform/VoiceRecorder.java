package so.stencil.platform;

import android.app.Activity;
import android.content.Context;
import android.content.pm.PackageManager;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.media.audiofx.NoiseSuppressor;
import android.util.Log;
import java.io.ByteArrayOutputStream;
import java.util.Arrays;

/**
 * Lightweight 16 kHz mono signed PCM16LE microphone recorder for voice dictation.
 * Caps capture at 7.5 MiB (~245 s) to stay safely under host STT upload limits.
 *
 * Enforces exclusive ownership ({@link #OWNER_DICTATION} vs {@link #OWNER_OVERLAY})
 * keyed by {@code captureId} so background chat dictation and the Carly overlay
 * never steal or cancel each other's audio stream.
 */
final class VoiceRecorder {
    private static final String TAG = "stencil";
    static final String RECORD_AUDIO = "android.permission.RECORD_AUDIO";
    static final int PERMISSION_REQUEST = 5;

    static final int OWNER_NONE = 0;
    static final int OWNER_DICTATION = 1;
    static final int OWNER_OVERLAY = 2;

    interface Listener {
        void onLimitReached(long captureId, byte[] pcm);
        void onReadError(long captureId, String error);
    }

    private static final int SAMPLE_RATE = 16000;
    private static final int BYTES_PER_MS = (SAMPLE_RATE * 2) / 1000; // 32 bytes/ms
    private static final int MAX_BYTES = 7 * 1024 * 1024 + 512 * 1024;

    private static final Object LOCK = new Object();
    private static volatile boolean recording;
    // A call reserves the same microphone before its service starts, including
    // during mute. Never expose it as a dictation to legacy stop/cancel calls.
    private static long callEpoch;
    private static volatile boolean silenced;

    static boolean reserveCall(long epoch) {
        synchronized (LOCK) {
            if (recording || callEpoch != 0 || epoch == 0) return false;
            callEpoch = epoch;
            return true;
        }
    }

    static void releaseCall(long epoch) {
        synchronized (LOCK) {
            if (callEpoch == epoch) callEpoch = 0;
        }
    }

    static String recordingStatus() {
        synchronized (LOCK) {
            if (!recording || activeOwner != OWNER_DICTATION) return null;
            return "{\"capture_id\":" + activeCaptureId + ",\"captured_ms\":" + capturedMs()
                    + ",\"level\":" + rmsLevel() + ",\"paused\":" + paused
                    + ",\"silenced\":" + silenced + "}";
        }
    }

    static boolean isSilenced(AudioRecord recorder) {
        if (android.os.Build.VERSION.SDK_INT < 29) return false;
        android.media.AudioRecordingConfiguration config = recorder.getActiveRecordingConfiguration();
        return config != null && config.isClientSilenced();
    }
    private static volatile boolean paused;
    private static volatile float rms;
    private static volatile int activeOwner = OWNER_NONE;
    private static volatile long activeCaptureId = 0L;
    private static volatile long capturedBytes = 0L;
    private static final class ZeroingByteArrayOutputStream extends ByteArrayOutputStream {
        ZeroingByteArrayOutputStream(int size) {
            super(size);
        }

        void wipeAndReset() {
            if (buf != null) {
                Arrays.fill(buf, (byte) 0);
            }
            count = 0;
        }
    }

    private static AudioRecord audioRecord;
    private static NoiseSuppressor noiseSuppressor;
    private static Thread worker;
    private static ZeroingByteArrayOutputStream pcm;

    private VoiceRecorder() {}

    static boolean hasPermission(Context context) {
        return context.checkSelfPermission(RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED;
    }

    /**
     * Starts microphone recording from an Activity (legacy non-FGS entry point).
     */
    static String start(Activity activity) {
        if (!hasPermission(activity)) {
            activity.requestPermissions(new String[] {RECORD_AUDIO}, PERMISSION_REQUEST);
            return "permission_requested";
        }
        return startOwned(activity, OWNER_DICTATION, 0L, null);
    }

    /**
     * Starts microphone recording from a Service or Activity holding
     * {@code RECORD_AUDIO}, enforcing exclusive {@code (owner, captureId)}
     * ownership.
     */
    static String startOwned(Context context, int owner, long captureId, Listener listener) {
        if (!hasPermission(context)) {
            return "error: Разрешите микрофон в приложении";
        }
        synchronized (LOCK) {
            if (callEpoch != 0) return "error: Микрофон занят звонком";
            if (recording) {
                if (activeOwner == owner && activeCaptureId == captureId) {
                    return "ok";
                }
                return "error: Микрофон уже занят";
            }
            int minBuf = AudioRecord.getMinBufferSize(
                    SAMPLE_RATE,
                    AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT);
            if (minBuf <= 0) {
                return "error: audio buffer size unavailable";
            }
            int bufSize = Math.max(minBuf * 2, SAMPLE_RATE * 2 / 4);
            AudioRecord rec;
            try {
                rec = new AudioRecord(
                        MediaRecorder.AudioSource.VOICE_RECOGNITION,
                        SAMPLE_RATE,
                        AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT,
                        bufSize);
            } catch (SecurityException | IllegalArgumentException e) {
                return "error: " + e.getMessage();
            }
            if (rec.getState() != AudioRecord.STATE_INITIALIZED) {
                rec.release();
                return "error: AudioRecord failed to initialize";
            }
            ZeroingByteArrayOutputStream out = new ZeroingByteArrayOutputStream(SAMPLE_RATE * 2 * 4);
            NoiseSuppressor ns = null;
            try {
                if (NoiseSuppressor.isAvailable()) {
                    ns = NoiseSuppressor.create(rec.getAudioSessionId());
                    if (ns != null) {
                        ns.setEnabled(true);
                    }
                }
            } catch (Throwable t) {
                Log.w(TAG, "NoiseSuppressor unavailable: " + t.getMessage());
                if (ns != null) {
                    try {
                        ns.release();
                    } catch (Throwable ignored) {
                    }
                    ns = null;
                }
            }
            audioRecord = rec;
            noiseSuppressor = ns;
            pcm = out;
            rms = 0f;
            paused = false;
            capturedBytes = 0L;
            activeOwner = owner;
            activeCaptureId = captureId;
            silenced = false;
            recording = true;
            try {
                rec.startRecording();
            } catch (IllegalStateException e) {
                recording = false;
                activeOwner = OWNER_NONE;
                activeCaptureId = 0L;
                if (ns != null) {
                    try {
                        ns.release();
                    } catch (Throwable ignored) {
                    }
                }
                rec.release();
                audioRecord = null;
                noiseSuppressor = null;
                pcm = null;
                return "error: " + e.getMessage();
            }
            final AudioRecord localRec = rec;
            final NoiseSuppressor localNs = ns;
            final ZeroingByteArrayOutputStream localOut = out;
            final long localId = captureId;
            final int localOwner = owner;
            Thread t = new Thread(() -> {
                byte[] chunk = new byte[3200]; // 100 ms at 16 kHz PCM16LE
                boolean limitHit = false;
                String readError = null;
                while (recording) {
                    int n = localRec.read(chunk, 0, chunk.length);
                    if (n > 0) {
                        try {
                            silenced = isSilenced(localRec);
                        } catch (RuntimeException unavailable) {
                            // Monitoring is best effort on vendor AudioRecord implementations.
                            silenced = false;
                        }
                        if (paused) {
                            rms = 0f;
                            continue;
                        }
                        double sumSq = 0.0;
                        int samples = n / 2;
                        for (int i = 0; i + 1 < n; i += 2) {
                            int lo = chunk[i] & 0xFF;
                            int hi = chunk[i + 1];
                            short s = (short) ((hi << 8) | lo);
                            double norm = s / 32768.0;
                            sumSq += norm * norm;
                        }
                        if (samples > 0) {
                            double raw = Math.sqrt(sumSq / samples);
                            // Perceptual curve so conversational speech produces lively waveform bars.
                            double scaled = Math.min(1.0, raw * 7.5);
                            rms = (float) Math.pow(scaled, 0.65);
                        }
                        synchronized (localOut) {
                            int remaining = MAX_BYTES - localOut.size();
                            if (remaining <= 0) {
                                limitHit = true;
                                break;
                            }
                            int toWrite = Math.min(n, remaining);
                            localOut.write(chunk, 0, toWrite);
                            capturedBytes = localOut.size();
                            if (localOut.size() >= MAX_BYTES) {
                                limitHit = true;
                                break;
                            }
                        }
                    } else if (n < 0) {
                        Log.w(TAG, "AudioRecord.read returned " + n);
                        if (recording) {
                            readError = "Ошибка чтения микрофона (" + n + ")";
                        }
                        break;
                    }
                }
                if (limitHit || readError != null) {
                    byte[] finalized = null;
                    boolean shouldRelease = false;
                    synchronized (LOCK) {
                        if (audioRecord == localRec
                                && activeOwner == localOwner
                                && activeCaptureId == localId) {
                            recording = false;
                            paused = false;
                            activeOwner = OWNER_NONE;
                            activeCaptureId = 0L;
                            audioRecord = null;
                            noiseSuppressor = null;
                            worker = null;
                            pcm = null;
                            rms = 0f;
                            shouldRelease = true;
                        }
                    }
                    if (shouldRelease) {
                        try {
                            localRec.stop();
                        } catch (IllegalStateException ignored) {
                        }
                        if (localNs != null) {
                            try {
                                localNs.release();
                            } catch (Throwable ignored) {
                            }
                        }
                        localRec.release();
                        if (limitHit) {
                            synchronized (localOut) {
                                finalized = localOut.toByteArray();
                                localOut.wipeAndReset();
                            }
                            if (listener != null) {
                                listener.onLimitReached(localId, finalized);
                            }
                        } else {
                            synchronized (localOut) {
                                localOut.wipeAndReset();
                            }
                            if (listener != null) {
                                listener.onReadError(localId, readError);
                            }
                        }
                    }
                }
            }, "stencil-voice-rec");
            worker = t;
            t.start();
            return "ok";
        }
    }

    static String startWithContext(Context context) {
        return startOwned(context, OWNER_OVERLAY, 0L, null);
    }

    /** Stops recording and returns the captured 16 kHz mono PCM16LE bytes. */
    static byte[] stop() {
        return finish(true, OWNER_NONE, 0L, false);
    }

    static byte[] stopOwned(int owner, long captureId) {
        return finish(true, owner, captureId, true);
    }

    /** Stops recording and discards captured bytes. */
    static void cancel() {
        finish(false, OWNER_NONE, 0L, false);
    }

    static void cancelOwned(int owner, long captureId) {
        finish(false, owner, captureId, true);
    }

    static void pause() {
        synchronized (LOCK) {
            if (recording) {
                paused = true;
                rms = 0f;
            }
        }
    }

    static boolean pauseOwned(int owner, long captureId) {
        synchronized (LOCK) {
            if (recording && activeOwner == owner && activeCaptureId == captureId) {
                paused = true;
                rms = 0f;
                return true;
            }
            return false;
        }
    }

    static void resume() {
        synchronized (LOCK) {
            if (recording) {
                paused = false;
            }
        }
    }

    static boolean resumeOwned(int owner, long captureId) {
        synchronized (LOCK) {
            if (recording && activeOwner == owner && activeCaptureId == captureId) {
                paused = false;
                return true;
            }
            return false;
        }
    }

    static boolean isPaused() {
        return recording && paused;
    }

    static boolean isOwnedBy(int owner, long captureId) {
        synchronized (LOCK) {
            return recording && activeOwner == owner && activeCaptureId == captureId;
        }
    }

    static int activeOwner() {
        return recording ? activeOwner : OWNER_NONE;
    }

    static long activeCaptureId() {
        return recording ? activeCaptureId : 0L;
    }

    static long capturedMs() {
        return capturedBytes / BYTES_PER_MS;
    }

    private static byte[] finish(boolean keepBytes, int owner, long captureId, boolean checkOwner) {
        AudioRecord rec;
        NoiseSuppressor ns;
        Thread t;
        ZeroingByteArrayOutputStream out;
        synchronized (LOCK) {
            if (checkOwner && (!recording || activeOwner != owner || activeCaptureId != captureId)) {
                return new byte[0];
            }
            recording = false;
            paused = false;
            activeOwner = OWNER_NONE;
            activeCaptureId = 0L;
            rec = audioRecord;
            ns = noiseSuppressor;
            t = worker;
            out = pcm;
            audioRecord = null;
            noiseSuppressor = null;
            worker = null;
            pcm = null;
            rms = 0f;
            capturedBytes = 0L;
        }
        if (rec != null) {
            try {
                rec.stop();
            } catch (IllegalStateException ignored) {
            }
        }
        if (t != null && t != Thread.currentThread()) {
            try {
                t.join(1500);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
        }
        if (ns != null) {
            try {
                ns.release();
            } catch (Throwable ignored) {
            }
        }
        if (rec != null) {
            rec.release();
        }
        if (!keepBytes || out == null) {
            if (out != null) {
                synchronized (out) {
                    out.wipeAndReset();
                }
            }
            return new byte[0];
        }
        synchronized (out) {
            byte[] copy = out.toByteArray();
            out.wipeAndReset();
            return copy;
        }
    }

    static boolean isRecording() {
        return recording;
    }

    static float rmsLevel() {
        return (recording && !paused) ? rms : 0f;
    }
}
