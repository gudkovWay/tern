package so.stencil.platform;

import android.text.InputType;

import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.Arrays;
import java.util.HashSet;
import java.util.Set;

/** Host regression for numbered IME edits reaching the activity's JNI boundary. */
public final class StencilActivityDispatchTest {
    private static final Class<StencilActivity> ACTIVITY = StencilActivity.class;

    private StencilActivityDispatchTest() {}

    /**
     * A terminal whose input takes no input method asks for raw keys (a visible
     * password: keyboards commit each key, suggest nothing); otherwise it keeps
     * plain text, still without suggestions.
     */
    private static void checkInputTypes() {
        int raw = StencilActivity.editorInputType(true);
        int composing = StencilActivity.editorInputType(false);
        int variation = InputType.TYPE_MASK_VARIATION;
        int suggestions = InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
        if ((raw & InputType.TYPE_MASK_CLASS) != InputType.TYPE_CLASS_TEXT
                || (raw & variation) != InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
                || (raw & suggestions) == 0) {
            throw new AssertionError("Raw keys are not a visible password: " + raw);
        }
        if ((composing & InputType.TYPE_MASK_CLASS) != InputType.TYPE_CLASS_TEXT
                || (composing & variation) != InputType.TYPE_TEXT_VARIATION_NORMAL
                || (composing & suggestions) == 0) {
            throw new AssertionError("Composing input is not plain text: " + composing);
        }
    }

    /** Non-secret editors advertise image MIME types for IME commitContent; secrets advertise none. */
    private static void checkContentMimeTypes() {
        String[] types = StencilActivity.editorContentMimeTypes(false);
        if (types == null) {
            throw new AssertionError("Non-secret editor advertised null contentMimeTypes");
        }
        Set<String> set = new HashSet<>(Arrays.asList(types));
        for (String expected : new String[] {
                "image/png", "image/jpeg", "image/webp", "image/gif", "image/*"}) {
            if (!set.contains(expected)) {
                throw new AssertionError("Missing contentMimeType: " + expected);
            }
        }
        if (StencilActivity.editorContentMimeTypes(true) != null) {
            throw new AssertionError("Secret editor must not advertise image contentMimeTypes");
        }
        if (!StencilActivity.isImageMimeType("image/png")
                || !StencilActivity.isImageMimeType("IMAGE/JPEG; charset=binary")
                || !StencilActivity.isImageMimeType("image/*")
                || StencilActivity.isImageMimeType(null)
                || StencilActivity.isImageMimeType("")
                || StencilActivity.isImageMimeType("image/")
                || StencilActivity.isImageMimeType("text/plain")
                || StencilActivity.isImageMimeType("application/pdf")) {
            throw new AssertionError("Unexpected isImageMimeType classification");
        }
    }

    /** Verifies nativeCommitContent reaches its exact unlinked JNI boundary. */
    private static void checkCommitContentBoundary() throws Exception {
        Method commit = ACTIVITY.getDeclaredMethod(
                "nativeCommitContent", long.class, String.class, byte[].class);
        commit.setAccessible(true);
        try {
            commit.invoke(null, 41L, "image/png", new byte[] {(byte) 0x89, 'P', 'N', 'G'});
            throw new AssertionError("nativeCommitContent returned without reaching JNI boundary");
        } catch (InvocationTargetException invocation) {
            Throwable cause = invocation.getCause();
            if (!(cause instanceof UnsatisfiedLinkError)) {
                throw new AssertionError("nativeCommitContent did not reach JNI boundary", cause);
            }
            StackTraceElement[] trace = cause.getStackTrace();
            if (trace.length == 0 || !trace[0].getClassName().equals(ACTIVITY.getName())
                    || !trace[0].getMethodName().equals("nativeCommitContent")
                    || !trace[0].isNativeMethod()) {
                throw new AssertionError("nativeCommitContent reached the wrong JNI boundary", cause);
            }
        }
    }

    /** Runs against the real Android SDK jar; no Android runtime or native library is loaded. */
    public static void main(String[] args) throws Exception {
        // SDK constructors throw "Stub!" outside Android. Allocate only the activity's
        // Java state: setTextInput and send need no framework services while editor
        // is null. The production source is compiled unchanged beside this test.
        Class<?> unsafeClass = Class.forName("sun.misc.Unsafe");
        Field singleton = unsafeClass.getDeclaredField("theUnsafe");
        singleton.setAccessible(true);
        Object unsafe = singleton.get(null);
        Method allocate = unsafeClass.getMethod("allocateInstance", Class.class);
        StencilActivity activity = (StencilActivity) allocate.invoke(unsafe, ACTIVITY);
        Method send = ACTIVITY.getDeclaredMethod("send", long.class, int.class,
                String.class, int.class, int.class);
        send.setAccessible(true);

        activity.setTextInput(41, true, false, true, false, false);
        Field event = ACTIVITY.getDeclaredField("SELECT");
        event.setAccessible(true);
        try {
            send.invoke(activity, 41L, event.getInt(null), "", 0, 0);
            throw new AssertionError("Selection returned without reaching the unlinked JNI boundary");
        } catch (InvocationTargetException invocation) {
            Throwable cause = invocation.getCause();
            // The real native declaration is intentionally unlinked on this JVM.
            // Recursion instead throws StackOverflowError; another failure must not
            // masquerade as successful dispatch to nativeEdit.
            if (!(cause instanceof UnsatisfiedLinkError)) {
                throw new AssertionError("Selection did not reach nativeEdit", cause);
            }
            StackTraceElement[] trace = cause.getStackTrace();
            if (trace.length == 0 || !trace[0].getClassName().equals(ACTIVITY.getName())
                    || !trace[0].getMethodName().equals("nativeEdit")
                    || !trace[0].isNativeMethod()) {
                throw new AssertionError("Selection reached the wrong JNI boundary", cause);
            }
        }
        checkInputTypes();
        checkContentMimeTypes();
        checkCommitContentBoundary();
        System.out.println("Android IME dispatch regression passed");
    }
}
