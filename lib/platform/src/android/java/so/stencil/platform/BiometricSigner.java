package so.stencil.platform;

import android.app.Activity;
import android.hardware.biometrics.BiometricManager;
import android.hardware.biometrics.BiometricPrompt;
import android.os.Build;
import android.os.CancellationSignal;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyPermanentlyInvalidatedException;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import android.util.Log;
import java.nio.charset.StandardCharsets;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.PrivateKey;
import java.security.PublicKey;
import java.security.Signature;
import java.security.spec.ECGenParameterSpec;

/**
 * Hardware-backed Android Keystore ECDSA P-256 (secp256r1) signer gated by
 * per-use system {@link BiometricPrompt}. Returns standard padded Base64 X.509
 * SPKI DER public keys and ASN.1 DER SHA256withECDSA signatures.
 */
final class BiometricSigner {
    private static final String TAG = "stencil";
    private static final String STORE = "AndroidKeyStore";
    private static final String ALIAS = "stencil_biometric_p256_v1";

    private BiometricSigner() {}

    /**
     * Ensures the per-use ECDSA P-256 key exists in Android Keystore and returns
     * its X.509 SPKI DER public key encoded as standard Base64 without newlines.
     */
    static String ensurePublicKeySpkiB64() throws Exception {
        KeyStore ks = KeyStore.getInstance(STORE);
        ks.load(null);
        if (!ks.containsAlias(ALIAS)) {
            generateKeyPair();
        }
        KeyStore.Entry entry = ks.getEntry(ALIAS, null);
        if (!(entry instanceof KeyStore.PrivateKeyEntry)) {
            ks.deleteEntry(ALIAS);
            generateKeyPair();
            entry = ks.getEntry(ALIAS, null);
        }
        PublicKey pub = ((KeyStore.PrivateKeyEntry) entry).getCertificate().getPublicKey();
        return Base64.encodeToString(pub.getEncoded(), Base64.NO_WRAP);
    }

    /**
     * Deletes and regenerates the biometric key pair (for key rotation / recovery
     * after biometric enrollment changes).
     */
    static String resetPublicKeySpkiB64() throws Exception {
        KeyStore ks = KeyStore.getInstance(STORE);
        ks.load(null);
        if (ks.containsAlias(ALIAS)) {
            ks.deleteEntry(ALIAS);
        }
        generateKeyPair();
        return ensurePublicKeySpkiB64();
    }

    private static void generateKeyPair() throws Exception {
        KeyPairGenerator kpg = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, STORE);
        KeyGenParameterSpec.Builder builder = new KeyGenParameterSpec.Builder(
                ALIAS,
                KeyProperties.PURPOSE_SIGN)
                .setAlgorithmParameterSpec(new ECGenParameterSpec("secp256r1"))
                .setDigests(KeyProperties.DIGEST_SHA256)
                .setUserAuthenticationRequired(true);
        if (Build.VERSION.SDK_INT >= 30) {
            builder.setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG);
        } else {
            setLegacyValidity(builder);
        }
        if (Build.VERSION.SDK_INT >= 24) {
            builder.setInvalidatedByBiometricEnrollment(true);
        }
        kpg.initialize(builder.build());
        kpg.generateKeyPair();
    }

    @SuppressWarnings("deprecation")
    private static void setLegacyValidity(KeyGenParameterSpec.Builder builder) {
        builder.setUserAuthenticationValidityDurationSeconds(-1);
    }

    /**
     * Prompts the user with system {@link BiometricPrompt} bound to a
     * {@link BiometricPrompt.CryptoObject} wrapping the Keystore ECDSA P-256
     * {@link Signature} instance, then delivers the Base64 ASN.1 DER signature
     * (or error string) back to {@link StencilActivity#deliverBiometricSigned}.
     */
    static void sign(
            final Activity activity,
            final long reqId,
            final String title,
            final String subtitle,
            final String canonicalPayload) {
        activity.runOnUiThread(() -> {
            try {
                Signature sig = initSignature();
                BiometricPrompt.Builder builder = new BiometricPrompt.Builder(activity)
                        .setTitle(title != null && !title.isEmpty() ? title : "Confirm action")
                        .setNegativeButton("Cancel", activity.getMainExecutor(), (dialog, which) ->
                                StencilActivity.deliverBiometricSigned(reqId, null, "cancelled"));
                if (subtitle != null && !subtitle.isEmpty()) {
                    builder.setSubtitle(subtitle);
                }
                if (Build.VERSION.SDK_INT >= 30) {
                    builder.setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG);
                }
                BiometricPrompt prompt = builder.build();
                CancellationSignal cancel = new CancellationSignal();
                prompt.authenticate(
                        new BiometricPrompt.CryptoObject(sig),
                        cancel,
                        activity.getMainExecutor(),
                        new BiometricPrompt.AuthenticationCallback() {
                            @Override
                            public void onAuthenticationSucceeded(
                                    BiometricPrompt.AuthenticationResult result) {
                                try {
                                    BiometricPrompt.CryptoObject co = result.getCryptoObject();
                                    Signature unlocked = co != null ? co.getSignature() : null;
                                    if (unlocked == null) {
                                        StencilActivity.deliverBiometricSigned(
                                                reqId, null, "crypto_object_missing");
                                        return;
                                    }
                                    unlocked.update(canonicalPayload.getBytes(StandardCharsets.UTF_8));
                                    byte[] der = unlocked.sign();
                                    String b64 = Base64.encodeToString(der, Base64.NO_WRAP);
                                    StencilActivity.deliverBiometricSigned(reqId, b64, null);
                                } catch (Exception e) {
                                    Log.w(TAG, "biometric signing failed", e);
                                    StencilActivity.deliverBiometricSigned(
                                            reqId, null, "sign_failed: " + e.getMessage());
                                }
                            }

                            @Override
                            public void onAuthenticationError(int errorCode, CharSequence errString) {
                                StencilActivity.deliverBiometricSigned(
                                        reqId,
                                        null,
                                        errString != null ? errString.toString() : ("error_" + errorCode));
                            }

                            @Override
                            public void onAuthenticationFailed() {
                                // System prompt stays open for retry.
                            }
                        });
            } catch (KeyPermanentlyInvalidatedException e) {
                Log.w(TAG, "biometric key invalidated", e);
                StencilActivity.deliverBiometricSigned(reqId, null, "key_invalidated");
            } catch (Exception e) {
                Log.w(TAG, "biometric prompt setup failed", e);
                StencilActivity.deliverBiometricSigned(
                        reqId, null, "setup_failed: " + e.getMessage());
            }
        });
    }

    interface AppUnlockCallback {
        void onUnlocked();
        void onCancelled();
        void onError(String message);
    }

    /**
     * Returns whether the device has strong biometrics or a device lock screen
     * (PIN/pattern/password) enrolled for gating app entry.
     */
    static boolean canAuthenticateApp(Activity activity) {
        if (Build.VERSION.SDK_INT < 29) {
            return false;
        }
        BiometricManager bm = activity.getSystemService(BiometricManager.class);
        if (bm == null) {
            return false;
        }
        if (Build.VERSION.SDK_INT >= 30) {
            int res = bm.canAuthenticate(
                    BiometricManager.Authenticators.BIOMETRIC_STRONG
                            | BiometricManager.Authenticators.DEVICE_CREDENTIAL);
            return res == BiometricManager.BIOMETRIC_SUCCESS;
        }
        return canAuthenticateLegacy(bm);
    }

    @SuppressWarnings("deprecation")
    private static boolean canAuthenticateLegacy(BiometricManager bm) {
        return bm.canAuthenticate() == BiometricManager.BIOMETRIC_SUCCESS;
    }

    /**
     * Prompts the user with system {@link BiometricPrompt} to unlock Tern
     * (fingerprint primary with device PIN/pattern fallback on API 30+).
     */
    static void authenticateApp(
            final Activity activity,
            final CancellationSignal cancel,
            final AppUnlockCallback callback) {
        activity.runOnUiThread(() -> {
            try {
                BiometricPrompt.Builder builder = new BiometricPrompt.Builder(activity)
                        .setTitle("Разблокировать Tern")
                        .setSubtitle("Подтвердите отпечатком для доступа к ПК и агентам");
                if (Build.VERSION.SDK_INT >= 30) {
                    builder.setAllowedAuthenticators(
                            BiometricManager.Authenticators.BIOMETRIC_STRONG
                                    | BiometricManager.Authenticators.DEVICE_CREDENTIAL);
                } else {
                    builder.setNegativeButton("Отмена", activity.getMainExecutor(), (dialog, which) ->
                            callback.onCancelled());
                }
                BiometricPrompt prompt = builder.build();
                prompt.authenticate(
                        cancel,
                        activity.getMainExecutor(),
                        new BiometricPrompt.AuthenticationCallback() {
                            @Override
                            public void onAuthenticationSucceeded(
                                    BiometricPrompt.AuthenticationResult result) {
                                callback.onUnlocked();
                            }

                            @Override
                            public void onAuthenticationError(int errorCode, CharSequence errString) {
                                if (errorCode == BiometricPrompt.BIOMETRIC_ERROR_USER_CANCELED
                                        || errorCode == BiometricPrompt.BIOMETRIC_ERROR_CANCELED) {
                                    callback.onCancelled();
                                } else {
                                    callback.onError(
                                            errString != null ? errString.toString() : ("error_" + errorCode));
                                }
                            }

                            @Override
                            public void onAuthenticationFailed() {
                                // System prompt stays open for retry.
                            }
                        });
            } catch (Exception e) {
                Log.w(TAG, "app unlock prompt setup failed", e);
                callback.onError(e.getMessage() != null ? e.getMessage() : "auth_failed");
            }
        });
    }

    private static Signature initSignature() throws Exception {
        KeyStore ks = KeyStore.getInstance(STORE);
        ks.load(null);
        if (!ks.containsAlias(ALIAS)) {
            generateKeyPair();
        }
        PrivateKey key = (PrivateKey) ks.getKey(ALIAS, null);
        if (key == null) {
            throw new IllegalStateException("keystore private key missing");
        }
        Signature sig = Signature.getInstance("SHA256withECDSA");
        sig.initSign(key);
        return sig;
    }
}
