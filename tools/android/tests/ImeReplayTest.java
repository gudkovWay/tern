package so.stencil.platform;

import android.content.ClipDescription;
import android.content.Context;
import android.net.Uri;
import android.os.Looper;
import android.text.InputType;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputContentInfo;

import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;

/**
 * Keyboards' input connection calls, replayed into the activity's real
 * connections on Android (tools/android/test-ime.sh). A simulated native field
 * answers the edits they send as native code does (ime.rs, the document's text
 * field): SELECT moves its selection, PREEDIT shows a composition over it,
 * COMMIT replaces it, DELETE presses Backspace and Delete, keys type. Its
 * reports come back to the activity after each call, as native code posts
 * them to the UI thread.
 */
public final class ImeReplayTest {
    private static final int COMMIT = 0;
    private static final int PREEDIT = 1;
    private static final int DELETE = 2;
    private static final int KEY_DOWN = 4;
    private static final int SELECT = 7;

    private static StencilActivity activity;
    private static View view;
    private static Field fieldMirror;
    private static long session = 100;
    private static Sim sim;
    // Native code's reports reach the activity one keyboard call late.
    private static boolean lag;

    private ImeReplayTest() {}

    /** The native side: a text field, or a terminal line (no field reported). */
    private static final class Sim {
        final boolean field;
        String text;
        int anchor;
        int focus;
        String preedit = "";
        final ArrayList<Object[]> reports = new ArrayList<>();
        final ArrayList<String> edits = new ArrayList<>();
        // How many reports were posted before the last keyboard call.
        int due;

        Sim(boolean field, String text) {
            this.field = field;
            this.text = text;
            anchor = focus = text.length();
        }

        int start() {
            return Math.min(anchor, focus);
        }

        int end() {
            return Math.max(anchor, focus);
        }

        void replace(String with) {
            int a = start();
            text = text.substring(0, a) + with + text.substring(end());
            anchor = focus = a + with.length();
        }

        void backspace() {
            if (anchor != focus) {
                replace("");
            } else if (focus > 0) {
                text = text.substring(0, focus - 1) + text.substring(focus);
                anchor = focus = focus - 1;
            }
        }

        void forwardDelete() {
            if (anchor != focus) {
                replace("");
            } else if (focus < text.length()) {
                text = text.substring(0, focus) + text.substring(focus + 1);
            }
        }

        void handle(long seq, int kind, String with, int start, int end) {
            edits.add(kind + ":'" + with + "'," + start + "," + end);
            switch (kind) {
                case SELECT:
                    anchor = Math.min(start, text.length());
                    focus = Math.min(end, text.length());
                    break;
                case PREEDIT:
                    preedit = with;
                    break;
                case COMMIT:
                    preedit = "";
                    if (!with.isEmpty()) {
                        replace(with);
                    } else if (anchor != focus) {
                        backspace();
                    }
                    break;
                case DELETE:
                    for (int n = 0; n < start; n++) {
                        backspace();
                    }
                    for (int n = 0; n < end; n++) {
                        forwardDelete();
                    }
                    break;
                case KEY_DOWN:
                    if (start == KeyEvent.KEYCODE_DEL) {
                        backspace();
                    } else if (!with.isEmpty()) {
                        replace(with);
                    }
                    break;
                default:
                    break;
            }
            if (field) {
                reports.add(new Object[] {seq, text, anchor, focus});
            }
        }

        /** What shows: the text with the composition at the selection. */
        String shown() {
            return text.substring(0, start()) + preedit + text.substring(end());
        }
    }

    /** Called by the shim (ime_replay.c) for each edit the activity sends native code. */
    public static void edit(long generation, long seq, int kind, String text, int start, int end) {
        if (generation == session) {
            sim.handle(seq, kind, text, start, end);
        }
    }

    /** Native code's reports reach the activity, as its UI thread runs them. */
    private static void settle() {
        int due = lag ? sim.due : sim.reports.size();
        ArrayList<Object[]> reports = new ArrayList<>(sim.reports.subList(0, due));
        sim.reports.subList(0, due).clear();
        sim.due = sim.reports.size();
        for (Object[] r : reports) {
            activity.setTextField(session, (Long) r[0], (String) r[1], (Integer) r[2],
                    (Integer) r[3], true);
        }
    }

    /** The keyboard's side of a connection; every call settles native code's reports. */
    private static final class Keyboard {
        private final String name;
        private InputConnection ic;
        private Object mirror;
        int restarts;

        Keyboard(String name) {
            this.name = name;
            connect();
        }

        private void connect() {
            try {
                mirror = fieldMirror.get(activity);
            } catch (IllegalAccessException e) {
                throw new AssertionError(e);
            }
            ic = view.onCreateInputConnection(new EditorInfo());
            if (ic == null) {
                throw new AssertionError(name + ": no input connection");
            }
        }

        /** Runs one call, then native code's reports; a restart reconnects. */
        void call(Runnable call) {
            call.run();
            settle();
            Object now;
            try {
                now = fieldMirror.get(activity);
            } catch (IllegalAccessException e) {
                throw new AssertionError(e);
            }
            if (now != mirror) {
                restarts++;
                connect();
            }
        }

        void batch(Runnable calls) {
            call(() -> {
                ic.beginBatchEdit();
                calls.run();
                ic.endBatchEdit();
            });
        }

        InputConnection ic() {
            return ic;
        }
    }

    private static boolean lagged;

    private static void start(boolean field, String text) {
        session++;
        lag = lagged;
        sim = new Sim(field, text);
        activity.setTextInput(session, true, false, false, false, false);
        if (field) {
            activity.setTextField(session, 0, text, text.length(), text.length(), true);
        } else {
            activity.setTextField(session, 0, null, 0, 0, false);
        }
    }

    private static void check(String name, Keyboard keyboard, String expected) {
        check(name, keyboard, expected, expected.length());
    }

    private static void check(String name, Keyboard keyboard, String expected, int cursor) {
        lag = false;
        settle();
        settle();
        name = (sim.field ? "field" : "terminal") + (lagged ? ", late reports" : "") + ": " + name;
        if (!sim.shown().equals(expected) || !sim.preedit.isEmpty()) {
            throw new AssertionError(name + ": native shows '" + sim.shown() + "' (composing '"
                    + sim.preedit + "'), not '" + expected + "'; edits " + sim.edits);
        }
        if (keyboard.restarts != 0) {
            throw new AssertionError(name + ": the input method restarted " + keyboard.restarts
                    + " times; edits " + sim.edits);
        }
        if (sim.field) {
            ExtractedText extracted = keyboard.ic().getExtractedText(new ExtractedTextRequest(), 0);
            String mirror = extracted.text.toString();
            if (!mirror.equals(expected) || extracted.selectionStart != cursor) {
                throw new AssertionError(name + ": the input method reads '" + mirror + "' at "
                        + extracted.selectionStart + ", not '" + expected + "'");
            }
        }
        if (sim.field && (sim.anchor != cursor || sim.focus != cursor)) {
            throw new AssertionError(name + ": native selects " + sim.anchor + ".." + sim.focus
                    + ", not " + cursor);
        }
        System.out.println("ok " + name);
    }

    /** Types {@code word} letter by letter as a composition. */
    private static void compose(Keyboard k, String word) {
        for (int n = 1; n <= word.length(); n++) {
            String part = word.substring(0, n);
            k.batch(() -> k.ic().setComposingText(part, 1));
            // SwiftKey reads all the text before the cursor, with styles, after each key.
            k.call(() -> k.ic().getExtractedText(new ExtractedTextRequest(), 0));
            k.call(() -> k.ic().getTextBeforeCursor(Integer.MAX_VALUE / 2, 1));
        }
    }

    /** SwiftKey's space: the word committed, then the space, in one batch. */
    private static void swiftKeySpace(Keyboard k, String word) {
        k.batch(() -> {
            k.ic().commitText(word, 1);
            k.ic().commitText(" ", 1);
        });
    }

    /**
     * SwiftKey types "hello world." in a field: each word composed and committed
     * with the space or period that ends it.
     */
    private static void swiftKeyHelloWorld(boolean field) {
        start(field, "");
        Keyboard k = new Keyboard("swiftkey");
        compose(k, "hello");
        swiftKeySpace(k, "hello");
        compose(k, "world");
        k.batch(() -> {
            k.ic().commitText("world", 1);
            k.ic().commitText(".", 1);
        });
        check("swiftkey commits words", k, "hello world.");
    }

    /**
     * Microsoft SwiftKey 9.13 typing "hello world." as recorded on Android 16: each
     * word finished, then its space or period committed; after the period it
     * re-marks "world." and finishes it, then adds a space. In a terminal it marks
     * offsets of its own (32..38, far before the text the connection made up),
     * which must not take back what was typed.
     */
    private static void swiftKeyRecorded(boolean field) {
        start(field, "");
        Keyboard k = new Keyboard("swiftkey recorded");
        compose(k, "hello");
        k.batch(() -> k.ic().finishComposingText());
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(" ", 1);
        });
        if (field) {
            k.batch(() -> {
                k.ic().setComposingRegion(6, 6);
                k.ic().finishComposingText();
            });
        }
        compose(k, "world");
        k.batch(() -> k.ic().finishComposingText());
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(".", 1);
        });
        int edits = sim.edits.size();
        k.batch(() -> {
            if (field) {
                k.ic().setComposingRegion(6, 12);
            } else {
                k.ic().setComposingRegion(32, 38);
            }
            k.ic().finishComposingText();
        });
        k.batch(() -> k.ic().commitText(" ", 1));
        noDeletion(edits);
        check("swiftkey's recorded hello world.", k, "hello world. ");
    }

    /**
     * After the period SwiftKey's region in a terminal names text the connection
     * doesn't know: what it composes there next goes in at the cursor, replacing
     * nothing typed before.
     */
    private static void swiftKeyForeignRegion() {
        start(false, "");
        Keyboard k = new Keyboard("foreign region");
        compose(k, "hello");
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(" ", 1);
        });
        compose(k, "world");
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(".", 1);
        });
        int edits = sim.edits.size();
        k.batch(() -> {
            k.ic().setComposingRegion(32, 38);
            k.ic().setComposingText("so", 1);
        });
        if (k.ic().replaceText(32, 38, "x", 1, null)) {
            throw new AssertionError("foreign region: replaced text the connection doesn't know");
        }
        k.batch(() -> k.ic().finishComposingText());
        noDeletion(edits);
        check("swiftkey's foreign region replaces nothing", k, "hello world.so");
    }

    /** No edit since the first {@code from} deleted native text. */
    private static void noDeletion(int from) {
        for (String edit : sim.edits.subList(from, sim.edits.size())) {
            if (edit.startsWith(DELETE + ":")) {
                throw new AssertionError("deleted native text: " + sim.edits.subList(from,
                        sim.edits.size()));
            }
        }
    }

    /** The word finished (finishComposingText) before the space is committed. */
    private static void finishThenSpace(boolean field) {
        start(field, "");
        Keyboard k = new Keyboard("finish");
        compose(k, "hello");
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(" ", 1);
        });
        compose(k, "world");
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(".", 1);
        });
        check("finished words", k, "hello world.");
    }

    /** Autocorrection: "wprld" becomes "world" as the period commits it. */
    private static void autocorrect(boolean field) {
        start(field, "hello ");
        Keyboard k = new Keyboard("autocorrect");
        compose(k, "wprld");
        k.batch(() -> {
            k.ic().setComposingText("world", 1);
            k.ic().commitText("world", 1);
            k.ic().commitText(".", 1);
        });
        check("autocorrected word", k, "hello world.");
    }

    /**
     * Smart punctuation: the space committed after "world" is taken back before the
     * period goes in.
     */
    private static void punctuationSwap(boolean field) {
        start(field, "hello ");
        Keyboard k = new Keyboard("punctuation");
        compose(k, "world");
        swiftKeySpace(k, "world");
        k.batch(() -> {
            k.ic().deleteSurroundingText(1, 0);
            k.ic().commitText(". ", 1);
        });
        check("space swapped for a period", k,
                "hello world. ");
    }

    /** A committed word re-marked and replaced (a tapped suggestion). */
    private static void recompose(boolean field) {
        start(field, "hello ");
        Keyboard k = new Keyboard("recompose");
        compose(k, "wprld");
        swiftKeySpace(k, "wprld");
        int end = k.ic().getSurroundingText(0, 0, 0).getOffset() - 1;
        k.batch(() -> {
            k.ic().setComposingRegion(end - 5, end);
            k.ic().commitText("world", 1);
        });
        check("suggestion replaces the word", k, "hello world ", 11);
    }

    /** EditorInfo advertises image MIME types and commitContent rejects invalid inputs. */
    private static void contentMimeTypesAndRejections(boolean field) {
        start(field, "");
        EditorInfo info = new EditorInfo();
        InputConnection ic = view.onCreateInputConnection(info);
        if (ic == null) {
            throw new AssertionError("contentMimeTypes: no input connection");
        }
        if (info.contentMimeTypes == null) {
            throw new AssertionError("contentMimeTypes: null for non-secret editor");
        }
        HashSet<String> offered = new HashSet<>(Arrays.asList(info.contentMimeTypes));
        for (String expected : new String[] {
                "image/png", "image/jpeg", "image/webp", "image/gif", "image/*"}) {
            if (!offered.contains(expected)) {
                throw new AssertionError("contentMimeTypes: missing " + expected);
            }
        }
        if (ic.commitContent(null, 0, null)) {
            throw new AssertionError("commitContent accepted null");
        }
        InputContentInfo textContent = new InputContentInfo(
                Uri.parse("content://example.provider/item/1"),
                new ClipDescription("txt", new String[] {"text/plain"}));
        if (ic.commitContent(textContent, 0, null)) {
            throw new AssertionError("commitContent accepted non-image MIME type");
        }

        // Secret inputs must not advertise or accept committed images.
        session++;
        activity.setTextInput(session, true, false, false, true, false);
        activity.setTextField(session, 0, field ? "" : null, 0, 0, false);
        EditorInfo secretInfo = new EditorInfo();
        InputConnection secretIc = view.onCreateInputConnection(secretInfo);
        if (secretIc == null) {
            throw new AssertionError("secret: no input connection");
        }
        if (secretInfo.contentMimeTypes != null && secretInfo.contentMimeTypes.length != 0) {
            throw new AssertionError("secret editor advertised image contentMimeTypes");
        }
        InputContentInfo imageContent = new InputContentInfo(
                Uri.parse("content://example.provider/img/1"),
                new ClipDescription("img", new String[] {"image/png"}));
        if (secretIc.commitContent(imageContent, 0, null)) {
            throw new AssertionError("secret editor accepted commitContent");
        }
        System.out.println("ok " + (field ? "field" : "terminal")
                + (lagged ? ", late reports" : "") + ": contentMimeTypes and commitContent guards");
    }

    private static void identicalFieldsKeepTheirOwnSelection() {
        start(true, "012");
        start(true, "012");
        EditorInfo info = new EditorInfo();
        InputConnection ic = view.onCreateInputConnection(info);
        if (ic == null || info.initialSelStart != 3 || info.initialSelEnd != 3
                || !"012".contentEquals(ic.getTextBeforeCursor(3, 0))) {
            throw new AssertionError("same-value focus change opened a terminal connection");
        }
        System.out.println("ok identical fields retain surrounding text and selection");
    }

    private static void numericKeyboard(boolean field) {
        start(field, "");
        for (boolean secret : new boolean[] {false, true}) {
            session++;
            activity.setTextField(session, 0, field ? "" : null, 0, 0, false);
            activity.setTextInput(session, true, false, false, secret, true);
            EditorInfo info = new EditorInfo();
            InputConnection ic = view.onCreateInputConnection(info);
            int want = InputType.TYPE_CLASS_NUMBER
                    | (secret ? InputType.TYPE_NUMBER_VARIATION_PASSWORD : 0);
            if (ic == null || info.inputType != want
                    || (info.imeOptions & EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING) == 0
                    || (info.contentMimeTypes != null && info.contentMimeTypes.length != 0)) {
                throw new AssertionError("wrong numeric editor: " + info.inputType);
            }
        }
        start(field, "");
        EditorInfo text = new EditorInfo();
        if (view.onCreateInputConnection(text) == null
                || (text.inputType & InputType.TYPE_MASK_CLASS) != InputType.TYPE_CLASS_TEXT) {
            throw new AssertionError("numeric keyboard leaked to a text field");
        }
        System.out.println("ok numeric keypad and return to text");
    }

    public static void main(String[] args) throws Exception {
        System.load(args[0]);
        Looper.prepareMainLooper();
        Class<?> threadClass = Class.forName("android.app.ActivityThread");
        Constructor<?> threadConstructor = threadClass.getDeclaredConstructor();
        threadConstructor.setAccessible(true);
        Object thread = threadConstructor.newInstance();
        Field current = threadClass.getDeclaredField("sCurrentActivityThread");
        current.setAccessible(true);
        current.set(null, thread);
        Context system = (Context) threadClass.getMethod("getSystemContext").invoke(thread);

        // The activity's Java state only, on the system context: no window, no
        // native library but the shim.
        Class<?> unsafeClass = Class.forName("sun.misc.Unsafe");
        Field singleton = unsafeClass.getDeclaredField("theUnsafe");
        singleton.setAccessible(true);
        Object unsafe = singleton.get(null);
        Method allocate = unsafeClass.getMethod("allocateInstance", Class.class);
        activity = (StencilActivity) allocate.invoke(unsafe, StencilActivity.class);
        Method attach = android.content.ContextWrapper.class.getDeclaredMethod(
                "attachBaseContext", Context.class);
        attach.setAccessible(true);
        attach.invoke(activity, system);
        Field theme = android.view.ContextThemeWrapper.class.getDeclaredField("mTheme");
        theme.setAccessible(true);
        theme.set(activity, system.getTheme());

        // The editor view, focused in a focused window.
        Class<?> viewClass = Class.forName("so.stencil.platform.StencilActivity$EditorView");
        Constructor<?> viewConstructor = viewClass.getDeclaredConstructor(StencilActivity.class);
        viewConstructor.setAccessible(true);
        view = (View) viewConstructor.newInstance(activity);
        Field flags = View.class.getDeclaredField("mPrivateFlags");
        flags.setAccessible(true);
        flags.setInt(view, flags.getInt(view) | 0x2 /* PFLAG_FOCUSED */);
        Class<?> infoClass = Class.forName("android.view.View$AttachInfo");
        Object info = allocate.invoke(unsafe, infoClass);
        Field windowFocus = infoClass.getDeclaredField("mHasWindowFocus");
        windowFocus.setAccessible(true);
        windowFocus.setBoolean(info, true);
        Field attachInfo = View.class.getDeclaredField("mAttachInfo");
        attachInfo.setAccessible(true);
        attachInfo.set(view, info);
        Field editor = StencilActivity.class.getDeclaredField("editor");
        editor.setAccessible(true);
        editor.set(activity, view);
        fieldMirror = StencilActivity.class.getDeclaredField("field");
        fieldMirror.setAccessible(true);

        int failed = 0;
        for (int mode = 0; mode < 4; mode++) {
            boolean field = mode % 2 == 0;
            lagged = mode >= 2;
            Runnable[] cases = {
                () -> swiftKeyHelloWorld(field),
                () -> finishThenSpace(field),
                () -> autocorrect(field),
                () -> punctuationSwap(field),
                () -> recompose(field),
                () -> contentMimeTypesAndRejections(field),
                () -> numericKeyboard(field),
                () -> {
                    if (field) {
                        identicalFieldsKeepTheirOwnSelection();
                    }
                },
                () -> swiftKeyRecorded(field),
                () -> {
                    if (!field) {
                        swiftKeyForeignRegion();
                    }
                },
            };
            for (Runnable c : cases) {
                try {
                    c.run();
                } catch (AssertionError e) {
                    failed++;
                    System.out.println("FAIL " + e.getMessage());
                }
            }
        }
        if (failed != 0) {
            System.out.println(failed + " failed");
            System.exit(1);
        }
        System.out.println("Android IME replay passed");
    }
}
