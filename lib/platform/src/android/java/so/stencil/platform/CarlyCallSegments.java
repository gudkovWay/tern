package so.stencil.platform;

import java.util.ArrayDeque;
import java.util.Arrays;

/** 20 ms PCM16LE frames. Serialized with mute/end and dequeue by the call. */
final class CarlyCallSegments {
    static final int FRAME = 640;
    private static final int PRE = 15 * FRAME;
    private static final int LIMIT = 1500 * FRAME;
    private static final int MAX_PENDING = 4;
    private final byte[] history = new byte[PRE];
    private final byte[] speech = new byte[LIMIT];
    private static final class Utterance {
        final long page;
        final byte[] samples;
        Utterance(long page, byte[] samples) {
            this.page = page;
            this.samples = samples;
        }
    }
    private final ArrayDeque<Utterance> ready = new ArrayDeque<>();
    // Stamp at the first voiced frame, not at the end of the trailing silence
    // or when a potentially busy recognizer eventually drains the queue.
    long selection;
    private long onset;
    private int cursor, buffered, length, attack, voiced, quiet;
    private double noise = 0.002;
    float level;
    long capturedMs;
    boolean overflow;

    boolean talking() { return length != 0; }
    long nextSelection() { return ready.isEmpty() ? -1 : ready.getFirst().page; }
    byte[] take() {
        Utterance next = ready.pollFirst();
        return next == null ? null : next.samples;
    }

    // True once per onset (barge-in), not for single clicks or trailing silence.
    boolean accept(byte[] frame) {
        long sum = 0;
        for (int i = 0; i < FRAME; i += 2) {
            int value = (frame[i] & 255) | (frame[i + 1] << 8);
            sum += value * value;
        }
        double rms = Math.sqrt(sum / (FRAME / 2.0)) / 32768.0;
        level = (float) Math.pow(Math.min(1, rms * 7.5), 0.65);
        capturedMs += 20;
        boolean voice = rms > Math.max(0.008, noise * (talking() ? 2 : 3));
        if (!talking()) {
            if (!voice) noise += (rms - noise) * 0.04;
            System.arraycopy(frame, 0, history, cursor, FRAME);
            cursor = (cursor + FRAME) % PRE;
            buffered = Math.min(PRE, buffered + FRAME);
            if (voice && attack == 0) onset = selection;
            attack = voice ? attack + 1 : 0;
            if (attack < 3) return false;
            int first = buffered == PRE ? PRE - cursor : 0;
            System.arraycopy(history, cursor, speech, 0, first);
            System.arraycopy(history, 0, speech, first, buffered - first);
            length = buffered;
            voiced = attack;
            attack = cursor = buffered = 0;
            return true;
        }
        System.arraycopy(frame, 0, speech, length, FRAME);
        length += FRAME;
        if (voice) voiced++;
        quiet = voice ? 0 : quiet + 1;
        if (quiet >= 30 || length == LIMIT) {
            if (voiced >= 6) {
                if (ready.size() == MAX_PENDING) {
                    // Never silently replay a backlog of stale commands.
                    clear();
                    overflow = true;
                    return false;
                }
                ready.addLast(new Utterance(onset, Arrays.copyOf(speech, length)));
            }
            Arrays.fill(speech, 0, length, (byte) 0);
            length = voiced = quiet = 0;
        }
        return false;
    }

    void clear() {
        while (!ready.isEmpty()) Arrays.fill(ready.removeFirst().samples, (byte) 0);
        Arrays.fill(history, (byte) 0);
        Arrays.fill(speech, 0, length, (byte) 0);
        cursor = buffered = length = attack = voiced = quiet = 0;
        noise = 0.002;
        level = 0;
        overflow = false;
    }
}
