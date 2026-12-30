package so.stencil.platform;

import java.io.IOException;
import java.io.RandomAccessFile;

/** Android's file synthesis output is a PCM WAV, never raw mixer input. */
final class CarlyCallWave {
    final int rate;
    final byte[] pcm;

    CarlyCallWave(RandomAccessFile file) throws IOException {
        file.seek(0);
        if (file.readInt() != 0x52494646 || Integer.reverseBytes(file.readInt()) != file.length() - 8
                || file.readInt() != 0x57415645 || file.readInt() != 0x666d7420
                || Integer.reverseBytes(file.readInt()) != 16 || file.readInt() != 0x01000100) {
            throw new IOException("Expected mono PCM WAV");
        }
        rate = Integer.reverseBytes(file.readInt());
        if (rate < 8000 || rate > 48000 || Integer.reverseBytes(file.readInt()) != rate * 2
                || file.readInt() != 0x02001000 || file.readInt() != 0x64617461) {
            throw new IOException("Expected PCM16LE");
        }
        int length = Integer.reverseBytes(file.readInt());
        if (length != file.length() - 44 || length <= 0 || length > 16 * 1024 * 1024
                || (length & 1) != 0) throw new IOException("Invalid audio length");
        pcm = new byte[length];
        file.readFully(pcm);
    }
}
