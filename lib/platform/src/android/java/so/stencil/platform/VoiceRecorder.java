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

/**
 * Lightweight 16 kHz mono signed PCM16LE microphone recorder for voice dictation.
 * Caps capture at 7.5 MiB (~245 s) to stay safely under host STT upload limits.
 */
final class VoiceRecorder {
    private static final String TAG = "stencil";
    private static final String RECORD_AUDIO = "android.permission.RECORD_AUDIO";
    static final int PERMISSION_REQUEST = 5;

    private static final int SAMPLE_RATE = 16000;
    private static final int MAX_BYTES = 7 * 1024 * 1024 + 512 * 1024;

    private static final Object LOCK = new Object();
    private static volatile boolean recording;
    private static volatile boolean paused;
    private static volatile float rms;
    private static AudioRecord audioRecord;
    private static NoiseSuppressor noiseSuppressor;
    private static Thread worker;
    private static ByteArrayOutputStream pcm;

    private VoiceRecorder() {}

    /**
     * Starts microphone recording. Returns {@code "ok"}, {@code "permission_requested"},
     * or an error string starting with {@code "error:"}.
     */
    static String start(Activity activity) {
        if (activity.checkSelfPermission(RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            activity.requestPermissions(new String[] {RECORD_AUDIO}, PERMISSION_REQUEST);
            return "permission_requested";
        }
        return startWithContext(activity);
    }

    /**
     * Starts microphone recording from a Service or Activity that already holds
     * {@code RECORD_AUDIO}. Returns {@code "ok"} or an error string.
     */
    static String startWithContext(Context context) {
        if (context.checkSelfPermission(RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            return "error: Разрешите микрофон в приложении";
        }
        synchronized (LOCK) {
            if (recording) {
                return "ok";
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
            ByteArrayOutputStream out = new ByteArrayOutputStream(SAMPLE_RATE * 2 * 4);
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
            recording = true;
            try {
                rec.startRecording();
            } catch (IllegalStateException e) {
                recording = false;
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
            Thread t = new Thread(() -> {
                byte[] chunk = new byte[3200]; // 100 ms at 16 kHz PCM16LE
                while (recording) {
                    int n = rec.read(chunk, 0, chunk.length);
                    if (n > 0) {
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
                        synchronized (out) {
                            if (out.size() + n <= MAX_BYTES) {
                                out.write(chunk, 0, n);
                            } else {
                                recording = false;
                                break;
                            }
                        }
                    } else if (n < 0) {
                        Log.w(TAG, "AudioRecord.read returned " + n);
                        break;
                    }
                }
            }, "stencil-voice-rec");
            worker = t;
            t.start();
            return "ok";
        }
    }

    /** Stops recording and returns the captured 16 kHz mono PCM16LE bytes. */
    static byte[] stop() {
        return finish(true);
    }

    /** Stops recording and discards captured bytes. */
    static void cancel() {
        finish(false);
    }

    static void pause() {
        if (recording) {
            paused = true;
            rms = 0f;
        }
    }

    static void resume() {
        if (recording) {
            paused = false;
        }
    }

    static boolean isPaused() {
        return recording && paused;
    }

    private static byte[] finish(boolean keepBytes) {
        AudioRecord rec;
        NoiseSuppressor ns;
        Thread t;
        ByteArrayOutputStream out;
        synchronized (LOCK) {
            recording = false;
            paused = false;
            rec = audioRecord;
            ns = noiseSuppressor;
            t = worker;
            out = pcm;
            audioRecord = null;
            noiseSuppressor = null;
            worker = null;
            pcm = null;
            rms = 0f;
        }
        if (rec != null) {
            try {
                rec.stop();
            } catch (IllegalStateException ignored) {
            }
        }
        if (t != null) {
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
            return new byte[0];
        }
        synchronized (out) {
            return out.toByteArray();
        }
    }

    static boolean isRecording() {
        return recording;
    }

    static float rmsLevel() {
        return (recording && !paused) ? rms : 0f;
    }
}
