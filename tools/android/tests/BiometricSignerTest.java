package so.stencil.platform;

import java.security.InvalidKeyException;
import java.security.KeyStore;

/** A missing signing key requires pairing, not a new identity on the next swipe. */
public final class BiometricSignerTest {
    private BiometricSignerTest() {}

    public static void main(String[] args) throws Exception {
        KeyStore empty = KeyStore.getInstance("JKS");
        empty.load(null, null);
        try {
            BiometricSigner.initSignature(empty);
            throw new AssertionError("Signing without an enrolled key");
        } catch (InvalidKeyException expected) {
            if (!"keystore private key missing".equals(expected.getMessage()) || empty.size() != 0) {
                throw new AssertionError("Missing key must not be replaced while signing", expected);
            }
        }
    }
}
