package so.stencil.platform;

import android.media.AudioDeviceInfo;
import java.io.File;
import java.io.IOException;
import java.io.RandomAccessFile;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.Arrays;

/** Host-JVM tests against production code; no Android runtime or microphone. */
public final class CarlyCallTest {
    private static void require(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }

    private static byte[] frame(int sample) {
        byte[] pcm = new byte[CarlyCallSegments.FRAME];
        for (int i = 0; i < pcm.length; i += 2) {
            pcm[i] = (byte) sample;
            pcm[i + 1] = (byte) (sample >> 8);
        }
        return pcm;
    }

    private static int send(CarlyCallSegments segments, int sample, int count) {
        int onsets = 0;
        byte[] pcm = frame(sample);
        for (int i = 0; i < count; i++) if (segments.accept(pcm)) onsets++;
        return onsets;
    }

    private static void utterance(CarlyCallSegments segments, int sample) {
        require(send(segments, sample, 10) == 1, "single barge-in");
        send(segments, 0, 30);
    }

    private static void boundaries() {
        CarlyCallSegments s = new CarlyCallSegments();
        send(s, 0, 60);
        require(send(s, Short.MIN_VALUE, 1) == 0, "click triggered barge-in");
        send(s, 0, 30);
        require(s.take() == null, "non-speech segment");
        for (int i = 1; i <= 20; i++) send(s, i, 1);
        require(send(s, -1025, 10) == 1 && s.talking(), "negative PCM16 onset");
        require(s.level > 0 && s.level <= 1, "invalid level");
        send(s, 0, 29);
        require(s.take() == null, "premature finalization");
        send(s, 0, 1);
        byte[] pcm = s.take();
        require(pcm.length == 52 * 640, "12 pre-roll, 10 speech, 30 tail");
        for (int i = 0; i < 12; i++) require(pcm[i * 640] == i + 9, "pre-roll wrap");
        require(pcm[12 * 640] == -1 && pcm[12 * 640 + 1] == -5, "PCM byte order");
        require(!s.talking() && s.take() == null, "duplicate completion");
        require(s.capturedMs == 151 * 20L, "clock includes quiet frames");
    }

    private static void lifetime() {
        CarlyCallSegments s = new CarlyCallSegments();
        send(s, 4096, 1500);
        require(s.take().length == 1500 * 640, "unbounded utterance");
        for (int i = 0; i < 350; i++) {
            utterance(s, 4096);
            require(s.take() != null, "session capped at dictation limit");
        }
        require(s.capturedMs > 245000, "short session");
        utterance(s, 1200);
        send(s, 1300, 10);
        long before = s.capturedMs;
        s.clear();
        require(s.take() == null && !s.talking() && s.level == 0, "audio leaked through mute");
        require(s.capturedMs == before, "duration lost on pause");
        utterance(s, 2200);
        byte[] pcm = s.take();
        require(Arrays.equals(frame(2200), Arrays.copyOf(pcm, 640)), "pre-mute audio replayed");
        utterance(s, 777);
        utterance(s, 888);
        require(s.take()[0] == (byte) 777 && s.take()[0] == (byte) 888, "FIFO order");
        for (int i = 0; i < 5; i++) utterance(s, 1200);
        require(s.overflow && s.take() == null, "stale commands after overflow");
    }

    private static void speechIsBoundAtOnset() {
        CarlyCallSegments s = new CarlyCallSegments();
        s.selection = 71;
        send(s, 1200, 1);
        s.selection = 72;
        send(s, 1200, 15);
        send(s, 0, 30);
        utterance(s, 777);
        s.selection = 73;
        require(s.nextSelection() == 71 && s.take() != null, "first choice moved during speech");
        require(s.nextSelection() == 72 && s.take() != null, "second choice moved in backlog");
        require(s.nextSelection() == -1 && s.take() == null, "stale choice stayed public");
        utterance(s, 999);
        s.clear();
        require(s.nextSelection() == -1, "selection survived a mute");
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
        require(CarlyCallAudio.personal(AudioDeviceInfo.TYPE_USB_HEADSET), "USB headset");
        for (int type : new int[] { AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
                AudioDeviceInfo.TYPE_BUILTIN_EARPIECE, AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
                AudioDeviceInfo.TYPE_BLE_SPEAKER, AudioDeviceInfo.TYPE_BLE_BROADCAST,
                AudioDeviceInfo.TYPE_USB_DEVICE, AudioDeviceInfo.TYPE_UNKNOWN }) {
            require(!CarlyCallAudio.personal(type), "non-exclusive route " + type);
        }
    }

    private static void wave() throws IOException {
        File temp = File.createTempFile("carly-call", ".wav");
        try (RandomAccessFile f = new RandomAccessFile(temp, "rw")) {
            ByteBuffer data = ByteBuffer.allocate(48).order(ByteOrder.LITTLE_ENDIAN);
            data.putInt(0x46464952).putInt(40).putInt(0x45564157).putInt(0x20746d66)
                    .putInt(16).putShort((short) 1).putShort((short) 1).putInt(24000)
                    .putInt(48000).putShort((short) 2).putShort((short) 16)
                    .putInt(0x61746164).putInt(4).putInt(0x04030201);
            f.write(data.array());
            CarlyCallWave parsed = new CarlyCallWave(f);
            require(parsed.rate == 24000 && Arrays.equals(parsed.pcm, new byte[] {1, 2, 3, 4}), "WAV data");
            for (int index : new int[] {0, 4, 18, 22, 26, 34, 36, 40}) {
                byte[] broken = data.array().clone();
                broken[index] ^= 3;
                f.seek(0);
                f.write(broken);
                try {
                    new CarlyCallWave(f);
                    throw new AssertionError("accepted invalid WAV at " + index);
                } catch (IOException expected) {}
            }
        } finally {
            if (!temp.delete()) throw new IOException("temporary WAV not removed");
        }
    }

    public static void main(String[] args) throws IOException {
        boundaries();
        lifetime();
        speechIsBoundAtOnset();
        ownership();
        routing();
        wave();
    }
}
