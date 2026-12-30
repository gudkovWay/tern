package so.stencil.platform;

import android.app.NotificationManager;
import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioDeviceCallback;
import android.media.AudioDeviceInfo;
import android.media.AudioFocusRequest;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRouting;
import android.media.AudioTrack;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.os.SystemClock;
import android.speech.tts.TextToSpeech;
import android.speech.tts.UtteranceProgressListener;
import android.speech.tts.Voice;
import java.io.File;
import java.io.IOException;
import java.io.RandomAccessFile;
import java.util.Arrays;
import java.util.List;
import java.util.function.Consumer;

/** Speech is synthesized to an unlinked private descriptor, never to the default
 * player. Only API 36 can prove the entire set of routed outputs. Older systems
 * retain microphone + text rather than trusting a single preferred device. */
final class CarlyCallAudio {
    private final Handler main = new Handler(Looper.getMainLooper());
    private static final String LOST = "Гарнитура отключена";
    private static final String NO_VOICE = "Офлайн-голос недоступен · ответ текстом";
    private final Context context;
    private final AudioManager manager;
    private final Consumer<String> end, report;
    private AudioFocusRequest focus;
    private AudioDeviceInfo target;
    private Runnable clearRoute;
    private TextToSpeech tts;
    private RandomAccessFile file;
    private String pending;
    private long pendingId;
    private boolean ready;
    private volatile boolean confirmed, closed;
    volatile boolean speaking;
    // Incremented synchronously even on the capture thread. A late engine callback
    // can neither resurrect interrupted speech nor play a subsequent file.
    private volatile long generation;
    private AudioTrack playing;

    CarlyCallAudio(Context context, Consumer<String> end, Consumer<String> report) {
        this.context = context;
        this.manager = context.getSystemService(AudioManager.class);
        this.end = end;
        this.report = report;
    }

    static boolean personal(int type) {
        return type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES
                || type == AudioDeviceInfo.TYPE_WIRED_HEADSET
                || type == AudioDeviceInfo.TYPE_USB_HEADSET
                || type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO
                || type == AudioDeviceInfo.TYPE_BLE_HEADSET;
    }

    private boolean selected(AudioDeviceInfo device) {
        return target != null && device != null && device.isSink()
                && device.getId() == target.getId() && device.getType() == target.getType();
    }

    private final AudioDeviceCallback devices = new AudioDeviceCallback() {
        @Override public void onAudioDevicesRemoved(AudioDeviceInfo[] removed) {
            for (AudioDeviceInfo device : removed) if (selected(device)) lost();
        }
    };

    private static AudioAttributes attributes(boolean call) {
        AudioAttributes.Builder builder = new AudioAttributes.Builder()
                .setUsage(call ? AudioAttributes.USAGE_VOICE_COMMUNICATION : AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH);
        if (Build.VERSION.SDK_INT >= 29) {
            builder.setAllowedCapturePolicy(AudioAttributes.ALLOW_CAPTURE_BY_NONE);
        }
        return builder.build();
    }

    void open() {
        focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
                .setAudioAttributes(attributes(true)).setWillPauseWhenDucked(true)
                .setOnAudioFocusChangeListener(change -> {
                    if (!closed && change < 0) end.accept("Звонок прерван другим аудиоприложением");
                }, main).build();
        if (manager.requestAudioFocus(focus) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
            end.accept("Аудиоканал занят");
            return;
        }
        if (Build.VERSION.SDK_INT < 36) return;
        AudioDeviceInfo current = manager.getCommunicationDevice();
        for (AudioDeviceInfo device : manager.getAvailableCommunicationDevices()) {
            if (!personal(device.getType()) || !device.isSink()) continue;
            if (target == null) target = device;
            if (current != null && device.getId() == current.getId()) {
                target = device;
                break;
            }
        }
        if (target == null) return;
        manager.registerAudioDeviceCallback(devices, main);
        AudioManager.OnCommunicationDeviceChangedListener listener = device -> {
            if (closed) return;
            if (selected(device)) confirm();
            else if (confirmed) lost();
        };
        manager.addOnCommunicationDeviceChangedListener(context.getMainExecutor(), listener);
        clearRoute = () -> {
            manager.unregisterAudioDeviceCallback(devices);
            manager.removeOnCommunicationDeviceChangedListener(listener);
            manager.clearCommunicationDevice();
            manager.setMode(AudioManager.MODE_NORMAL);
        };
        manager.setMode(AudioManager.MODE_IN_COMMUNICATION);
        if (!manager.setCommunicationDevice(target)) {
            lost();
            return;
        }
        if (selected(manager.getCommunicationDevice())) confirm();
        main.postDelayed(() -> { if (!closed && !confirmed) lost(); }, 5000);
    }

    private void confirm() {
        if (confirmed || closed || !selected(manager.getCommunicationDevice())) return;
        confirmed = true;
        StencilActivity.nativeCarlyCallWake();
        tts = new TextToSpeech(context, status -> main.post(() -> prepare(status)));
    }

    boolean headset() { return confirmed && !closed; }

    private void lost() {
        if (closed) return;
        confirmed = false;
        silence();
        end.accept(LOST);
    }

    private void prepare(int status) {
        if (closed) return;
        try {
            if (status == TextToSpeech.SUCCESS && tts.getVoices() != null) {
                for (Voice voice : tts.getVoices()) {
                    if (!voice.getLocale().getLanguage().equals("ru") || voice.isNetworkConnectionRequired()
                            || voice.getFeatures().contains(TextToSpeech.Engine.KEY_FEATURE_NOT_INSTALLED)) continue;
                    if (tts.setVoice(voice) != TextToSpeech.SUCCESS || !voice.equals(tts.getVoice())) continue;
                    tts.setOnUtteranceProgressListener(new UtteranceProgressListener() {
                        @Override public void onStart(String id) {}
                        @Override public void onDone(String id) { main.post(() -> synthesized(id, true)); }
                        @Override public void onError(String id) { main.post(() -> synthesized(id, false)); }
                    });
                    ready = true;
                    if (pending != null) synthesize(pending, pendingId);
                    return;
                }
            }
        } catch (RuntimeException unavailable) {
            // Fail closed: no network voice or engine-managed playback fallback.
        }
        pending = null;
        tts.shutdown();
        tts = null;
        report.accept(NO_VOICE);
    }

    void speak(String text) {
        if (!headset() || text.isEmpty()) return;
        long id = interrupt();
        main.post(() -> {
            if (!valid(id)) return;
            if (tts == null || text.length() > TextToSpeech.getMaxSpeechInputLength()) {
                report.accept(NO_VOICE);
            } else if (ready) synthesize(text, id);
            else {
                pendingId = id;
                pending = text;
            }
        });
    }

    private void synthesize(String text, long id) {
        pending = null;
        if (!valid(id)) return;
        try {
            Voice voice = tts.getVoice();
            if (voice == null || voice.isNetworkConnectionRequired()) throw new IOException();
            File path = File.createTempFile("call-", ".wav", context.getCacheDir());
            file = new RandomAccessFile(path, "rw");
            if (!path.delete()) throw new IOException();
            Bundle options = new Bundle();
            options.putString(TextToSpeech.Engine.KEY_FEATURE_EMBEDDED_SYNTHESIS, "true");
            try (ParcelFileDescriptor fd = ParcelFileDescriptor.dup(file.getFD())) {
                if (tts.synthesizeToFile(text, options, fd, Long.toString(id)) == TextToSpeech.SUCCESS) return;
            }
        } catch (RuntimeException | IOException unavailable) {
            // No private bytes are ever written to a named file.
        }
        closeFile();
        report.accept(NO_VOICE);
    }

    private void synthesized(String key, boolean success) {
        long id = generation;
        if (!valid(id) || !Long.toString(id).equals(key) || file == null) return;
        try {
            if (!success) throw new IOException();
            CarlyCallWave wave = new CarlyCallWave(file);
            startTrack(wave.rate, wave.pcm, id);
        } catch (IOException | RuntimeException error) {
            report.accept(NO_VOICE);
        } finally {
            closeFile();
        }
    }

    private void closeFile() {
        if (file == null) return;
        try { file.close(); } catch (IOException ignored) {}
        file = null;
    }

    private boolean valid(long id) { return headset() && generation == id; }

    private synchronized long interrupt() {
        long id = ++generation;
        speaking = false;
        if (playing != null) stopTrack(playing);
        main.post(() -> {
            if (generation != id) return;
            pending = null;
            if (tts != null) tts.stop();
            closeFile();
        });
        return id;
    }

    void silence() { interrupt(); }

    void volume(int delta) {
        if (delta == 0) return;
        try {
            manager.adjustStreamVolume(headset() ? AudioManager.STREAM_VOICE_CALL : AudioManager.STREAM_MUSIC,
                    delta > 0 ? AudioManager.ADJUST_RAISE : AudioManager.ADJUST_LOWER, 0);
        } catch (SecurityException denied) {
            report.accept("Android запрещает изменение громкости");
        }
    }

    private static boolean alertsAllowed(Context context, AudioManager audio) {
        return audio.getRingerMode() == AudioManager.RINGER_MODE_NORMAL
                && context.getSystemService(NotificationManager.class).getCurrentInterruptionFilter()
                == NotificationManager.INTERRUPTION_FILTER_ALL;
    }

    // Outside a call, never seize a communication device to emit a cue. Use
    // only an already selected personal media route and recheck the live track.
    static AudioDeviceInfo alertDevice(Context context) {
        if (Build.VERSION.SDK_INT < 36) return null;
        AudioManager audio = context.getSystemService(AudioManager.class);
        try {
            if (!alertsAllowed(context, audio) || audio.isMusicActive()) return null;
            List<AudioDeviceInfo> routes = audio.getAudioDevicesForAttributes(attributes(false));
            if (routes.size() != 1) return null;
            AudioDeviceInfo selected = routes.get(0);
            // An A2DP speaker isn't a headset. Only cue a classic Bluetooth
            // media route if it is also an available communication headset.
            if (selected.getType() == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP) {
                String address = selected.getAddress();
                if (address.isEmpty()) return null;
                for (AudioDeviceInfo device : audio.getAvailableCommunicationDevices()) {
                    if (device.getType() == AudioDeviceInfo.TYPE_BLUETOOTH_SCO
                            && address.equals(device.getAddress())) return selected;
                }
                return null;
            }
            return personal(selected.getType()) ? selected : null;
        } catch (RuntimeException unavailable) {
            return null;
        }
    }

    static void alert(Context context) {
        AudioDeviceInfo device = alertDevice(context);
        if (device == null) return;
        CarlyCallAudio alert = new CarlyCallAudio(context, ignored -> {}, ignored -> {});
        alert.target = device;
        alert.confirmed = true;
        alert.cue();
    }

    void cue() {
        if (!headset() || speaking || !alertsAllowed(context, manager)) return;
        long id = generation;
        main.post(() -> {
            if (!valid(id) || speaking || file != null || pending != null) return;
            byte[] tone = new byte[3200];
            for (int i = 0; i < tone.length / 2; i++) {
                int value = (int) (2400 * Math.sin(i * Math.PI / 10) * Math.sin(i * Math.PI / 1600));
                tone[2 * i] = (byte) value;
                tone[2 * i + 1] = (byte) (value >> 8);
            }
            startTrack(16000, tone, id);
        });
    }

    private boolean routed(AudioTrack track) {
        List<AudioDeviceInfo> routes = track.getRoutedDevices();
        return routes.size() == 1 && selected(routes.get(0))
                && (focus == null || selected(manager.getCommunicationDevice()));
    }

    private static void stopTrack(AudioTrack track) {
        try {
            track.setVolume(0);
            track.pause();
            track.flush();
        } catch (IllegalStateException disconnected) {
            // A dead AudioTrack must not prevent microphone teardown.
            track.release();
        }
    }

    private synchronized void startTrack(int rate, byte[] pcm, long id) {
        if (!valid(id)) {
            Arrays.fill(pcm, (byte) 0);
            return;
        }
        speaking = true;
        new Thread(() -> play(rate, pcm, id), "tern-private-audio").start();
    }

    private void play(int rate, byte[] pcm, long id) {
        AudioTrack track = null;
        AudioRouting.OnRoutingChangedListener listener = router -> {
            synchronized (this) {
                if (playing != router || !valid(id) || routed(playing)) return;
                stopTrack(playing);
            }
            lost();
        };
        try {
            if (!valid(id)) return;
            int quantum = rate / 200 * 2;
            int min = AudioTrack.getMinBufferSize(rate, AudioFormat.CHANNEL_OUT_MONO,
                    AudioFormat.ENCODING_PCM_16BIT);
            if (min <= 0) throw new IllegalStateException();
            track = new AudioTrack.Builder().setAudioAttributes(attributes(focus != null))
                    .setAudioFormat(new AudioFormat.Builder().setSampleRate(rate)
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_MONO).build())
                    .setBufferSizeInBytes(Math.max(min, quantum * 2)).build();
            if (!track.setPreferredDevice(target)) throw new IllegalStateException();
            track.setStartThresholdInFrames(quantum / 2);
            track.addOnRoutingChangedListener(listener, main);
            // Prime with silence. setPreferredDevice is a hint, not evidence.
            track.setVolume(0);
            if (track.write(new byte[quantum], 0, quantum) != quantum) throw new IllegalStateException();
            track.play();
            long deadline = SystemClock.elapsedRealtime() + 1000;
            while (valid(id) && track.getRoutedDevices().isEmpty()
                    && SystemClock.elapsedRealtime() < deadline) SystemClock.sleep(5);
            synchronized (this) {
                if (!valid(id)) return;
                if (!routed(track)) throw new IllegalStateException();
                playing = track;
                track.setVolume(1);
            }
            int sent = 0;
            deadline = SystemClock.elapsedRealtime() + pcm.length * 500L / rate + 3000;
            while (valid(id)) {
                int wrote = 0;
                synchronized (this) {
                    if (!valid(id)) return;
                    if (!routed(track) || SystemClock.elapsedRealtime() > deadline) throw new IllegalStateException();
                    int queued = sent + quantum - 2 * track.getPlaybackHeadPosition();
                    if (sent == pcm.length && queued <= 0) return;
                    if (sent < pcm.length && queued < quantum * 2) {
                        wrote = track.write(pcm, sent, Math.min(quantum, pcm.length - sent), AudioTrack.WRITE_NON_BLOCKING);
                        if (wrote < 0) throw new IllegalStateException();
                        sent += wrote;
                    }
                }
                if (wrote == 0) SystemClock.sleep(2);
            }
        } catch (RuntimeException unsafe) {
            if (valid(id)) lost();
        } finally {
            Arrays.fill(pcm, (byte) 0);
            synchronized (this) {
                if (playing == track) playing = null;
                if (generation == id) speaking = false;
            }
            if (track != null) {
                track.removeOnRoutingChangedListener(listener);
                track.release();
            }
            if (focus != null) StencilActivity.nativeCarlyCallWake();
        }
    }

    void close() {
        closed = true;
        silence();
        pending = null;
        closeFile();
        if (tts != null) tts.shutdown();
        tts = null;
        if (clearRoute != null) clearRoute.run();
        if (focus != null) manager.abandonAudioFocusRequest(focus);
    }
}
