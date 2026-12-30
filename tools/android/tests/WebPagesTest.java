package so.stencil.platform;

import java.lang.reflect.Modifier;

/** Android page navigation, preview links and lock visibility on the host JVM. */
public final class WebPagesTest {
    private static final String LOCAL = "http://127.0.0.1:47727/?v=5a315915#call/setup";
    private static final String PUBLIC = "https://example.org/проверка?q=1#part";

    private WebPagesTest() {}

    private static void expect(boolean ok, String message) {
        if (!ok) throw new AssertionError(message);
    }

    private static void addresses() {
        for (String url : new String[] {LOCAL, PUBLIC, "http://localhost:3000/", "http://[::1]:8000/",
                "HTTPS://example.org/", "about:blank"}) {
            expect(WebPages.canLoad(url), "Refused a web address: " + url);
        }
        for (String url : new String[] {null, "", "https:///missing-host", "http:relative", "//host/path",
                "javascript:alert(1)", "JaVaScRiPt:alert(1)", "file:///android_asset/test.html",
                "content://private/item", "intent://app", "data:text/html,hi", "about:config",
                "https://name:password@example.org/", "https://safe.example\\@other.example"}) {
            expect(!WebPages.canLoad(url), "Opened an invalid address: " + url);
        }
    }

    private static void lifecycle() {
        WebPages.PageState page = new WebPages.PageState(true);
        expect(page.navigate(LOCAL), "Preview navigation did not start");
        expect(!page.show(true, false, 1), "Creation alone displayed a hidden page");
        page.visible = true;
        expect(page.show(true, false, 1), "The focused page would stay blank");
        expect(!page.show(true, true, 1), "App lock left the panel above the activity");
        expect(!page.show(false, false, 1), "A paused activity kept displaying a panel");
        expect(!page.show(true, false, 0), "Frozen tab would intercept the overlay");
        page.visible = false;
        expect(page.commit(PUBLIC) && PUBLIC.equals(page.address), "Redirect lost its destination");
        expect(!page.show(true, false, 1), "A background commit reopened a hidden tab");
        page.visible = true;
        page.failed = true;
        expect(!page.commit(LOCAL) && PUBLIC.equals(page.address), "Late commit replaced the failed URL");
        expect(!page.show(true, false, 1), "A broken renderer obscured the error message");
        expect(page.navigate(page.address) && page.show(true, false, 1), "Reload did not recover");
        expect(!page.navigate("file:///secret") && !page.show(true, false, 1), "Unsafe navigation stayed visible");
        expect(page.navigate(LOCAL) && page.show(true, false, 1), "New address stayed blocked");
    }

    private static void unsupportedProfile() {
        WebPages.PageState page = new WebPages.PageState(false);
        page.visible = true;
        expect(!page.navigate(null), "Private creation put a URL in a persistent store");
        expect(!page.navigate(PUBLIC) && !page.commit(PUBLIC), "Private navigation escaped its profile");
        expect(!page.navigate(page.address), "Reload created a persistent page");
        expect(page.address == null && !page.show(true, false, 1), "Private URL persisted or became visible");
    }

    private static void zoom() {
        expect(WebPages.viewportPixels(1080, 1) == 1080, "Default viewport is not pixel-aligned");
        expect(WebPages.viewportPixels(1080, 1.5f) == 720, "150% page would be clipped instead of reflowed");
        expect(WebPages.viewportPixels(1080, 0.75f) == 1440, "Zoom out did not give the page more room");
        expect(WebPages.viewportPixels(0, 1) == 1, "Zero-sized panel caused division by zero");
    }

    private static void bridge() throws ReflectiveOperationException {
        Class<StencilActivity> host = StencilActivity.class;
        host.getMethod("webCommand", long.class, int.class, String.class);
        host.getMethod("webPlace", long.class, int.class, int.class, int.class, int.class, float[].class);
        host.getMethod("webOrder", long[].class);
        int flags = host.getDeclaredMethod("nativeWebEvent", long.class, int.class, int.class, String.class)
                .getModifiers();
        expect(Modifier.isStatic(flags) && Modifier.isNative(flags), "Missing WebView event callback");
    }

    public static void main(String[] args) throws Exception {
        addresses();
        lifecycle();
        unsupportedProfile();
        zoom();
        bridge();
        System.out.println("Android WebView navigation, lifecycle and callback regressions passed");
    }
}
