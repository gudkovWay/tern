package so.stencil.platform;

import android.content.Context;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.text.TextUtils;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Shared visual, parsing, and handoff helpers for the floating overlay surfaces.
 *
 * Keeps blur fallback, Russian relative-age copy, URL extraction, spotlight
 * marker parsing, and calm action-chip construction modular and consistent across
 * {@link FloatingAssistantService}, {@link OverlayRecallCard}, and
 * {@link QuickShareActivity}.
 */
final class OverlayActionsHelper {
    static final int COL_CARD_BLUR = 0xDE181B22;
    static final int COL_CARD_SOLID = 0xFF1C1F27;
    static final int COL_HAIRLINE_CARD = 0x24FFFFFF;
    static final int COL_GHOST_CHIP = 0x16FFFFFF;
    static final int COL_GHOST_BORDER = 0x1EFFFFFF;
    static final int COL_EMBER_CTA = 0xFFFF8F71;
    static final int COL_TEXT_PRIMARY = 0xFFF5F6FA;
    static final int COL_DARK_INK = 0xFF191C22;

    private static final Pattern URL_PATTERN =
            Pattern.compile("https?://[^\\s<>\"'\\)\\]]+", Pattern.CASE_INSENSITIVE);
    private static final String SPOTLIGHT_PREFIX = "[[spotlight:";
    private static final String SPOTLIGHT_SUFFIX = "]]";
    static final int MAX_CONTEXT_TITLE_CHARS = 128;
    static final int MAX_CONTEXT_TEXT_CHARS = 512;
    private static final Pattern SECRET_KV_PATTERN = Pattern.compile(
            "(?i)\\b(password|passwd|pwd|secret|token|api[_-]?key|access[_-]?token|refresh[_-]?token)\\s*[:=]\\s*\\S+");
    private static final Pattern SECRET_BEARER_PATTERN = Pattern.compile(
            "(?i)\\bBearer\\s+[A-Za-z0-9._\\-+/=]{12,}");
    private static final Pattern SECRET_PREFIX_PATTERN = Pattern.compile(
            "\\b(?:sk-[A-Za-z0-9_\\-]{16,}|gh[pousr]_[A-Za-z0-9]{16,}|xox[baprs]-[A-Za-z0-9\\-]{12,}|AIza[0-9A-Za-z_\\-]{20,}|eyJ[A-Za-z0-9_\\-]{10,}\\.[A-Za-z0-9_\\-]{10,}\\.[A-Za-z0-9_\\-]{10,})");
    private static final Pattern PRIVATE_KEY_PATTERN = Pattern.compile(
            "-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\\s\\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----");

    private OverlayActionsHelper() {}

    /**
     * Sanitizes and safely truncates contextual text captured from the overlay:
     * strips control characters, redacts obvious credentials/tokens/private keys,
     * and truncates to {@code maxChars} without splitting UTF-16 surrogate pairs.
     */
    static String sanitizeContextText(String raw, int maxChars) {
        if (raw == null || raw.isEmpty() || maxChars <= 0) {
            return "";
        }
        String cleaned = PRIVATE_KEY_PATTERN.matcher(raw).replaceAll("[redacted]");
        cleaned = SECRET_BEARER_PATTERN.matcher(cleaned).replaceAll("Bearer [redacted]");
        cleaned = SECRET_KV_PATTERN.matcher(cleaned).replaceAll("$1=[redacted]");
        cleaned = SECRET_PREFIX_PATTERN.matcher(cleaned).replaceAll("[redacted]");

        StringBuilder sb = new StringBuilder(Math.min(cleaned.length(), maxChars));
        boolean prevSpace = false;
        for (int i = 0; i < cleaned.length(); i++) {
            char c = cleaned.charAt(i);
            if (c < 0x20 || c == 0x7F || Character.isWhitespace(c)) {
                if (sb.length() > 0 && !prevSpace) {
                    if (sb.length() >= maxChars) break;
                    sb.append(' ');
                    prevSpace = true;
                }
            } else if (Character.isHighSurrogate(c)) {
                if (i + 1 < cleaned.length() && Character.isLowSurrogate(cleaned.charAt(i + 1))) {
                    if (sb.length() + 2 > maxChars) break;
                    sb.append(c);
                    sb.append(cleaned.charAt(++i));
                    prevSpace = false;
                }
            } else if (!Character.isLowSurrogate(c)) {
                if (sb.length() >= maxChars) break;
                sb.append(c);
                prevSpace = false;
            }
        }
        int end = sb.length();
        while (end > 0 && sb.charAt(end - 1) == ' ') {
            end--;
        }
        return sb.substring(0, end);
    }

    /** Pure JSON builder for structured Overlay Dot context capture. */
    static String buildContextJson(
            String packageName,
            String windowTitle,
            String focusedText,
            long timestampMs,
            boolean locked,
            boolean hasScreenshot,
            long targetPaneId,
            String targetLabel) {
        String safePkg = locked ? "" : sanitizeContextText(packageName, 128);
        String safeTitle = locked ? "" : sanitizeContextText(windowTitle, MAX_CONTEXT_TITLE_CHARS);
        String safeText = locked ? "" : sanitizeContextText(focusedText, MAX_CONTEXT_TEXT_CHARS);
        String safeTarget = locked ? "" : sanitizeContextText(targetLabel, 96);
        return "{\"packageName\":" + CarlyCallAudio.quoteJson(safePkg)
                + ",\"windowTitle\":" + CarlyCallAudio.quoteJson(safeTitle)
                + ",\"focusedText\":" + CarlyCallAudio.quoteJson(safeText)
                + ",\"timestampMs\":" + timestampMs
                + ",\"locked\":" + locked
                + ",\"hasScreenshot\":" + (!locked && hasScreenshot)
                + ",\"targetPaneId\":" + (locked ? 0L : Math.max(0L, targetPaneId))
                + ",\"targetLabel\":" + CarlyCallAudio.quoteJson(safeTarget) + "}";
    }

    static final class SpotlightSpec {
        final float x;
        final float y;
        final float w;
        final float h;
        final String caption;

        SpotlightSpec(float x, float y, float w, float h, String caption) {
            this.x = x;
            this.y = y;
            this.w = w;
            this.h = h;
            this.caption = caption != null ? caption : "";
        }
    }

    static final class ParsedReply {
        final String cleanText;
        final SpotlightSpec spotlight;

        ParsedReply(String cleanText, SpotlightSpec spotlight) {
            this.cleanText = cleanText != null ? cleanText : "";
            this.spotlight = spotlight;
        }
    }

    static final class HandoffPayload {
        final String title;
        final String text;
        final String url;

        HandoffPayload(String title, String text, String url) {
            this.title = title;
            this.text = text;
            this.url = url;
        }
    }

    /**
     * Strict Android 12+ cross-window blur check: returns {@code true} ONLY on
     * API 31+ when the window manager confirms blur is currently enabled.
     */
    static boolean isCrossWindowBlurSupported(WindowManager wm) {
        if (Build.VERSION.SDK_INT < 31 || wm == null) {
            return false;
        }
        try {
            return wm.isCrossWindowBlurEnabled();
        } catch (Throwable ignored) {
            return false;
        }
    }

    /**
     * Applies the dark-ember glass window background with strict API 31+ blur
     * gating ({@code setBackgroundBlurRadius(80)} + {@code 0xDE181B22}) and
     * fail-closed opaque {@code #FF1C1F27} fallback when blur is unavailable.
     */
    static void applyCardWindowSurface(
            Context context, Window window, WindowManager wm, float cornerRadiusDp) {
        if (window == null) {
            return;
        }
        boolean hasBlur = isCrossWindowBlurSupported(wm);
        GradientDrawable winBg = new GradientDrawable();
        winBg.setCornerRadius(dpf(context, cornerRadiusDp));
        winBg.setColor(hasBlur ? COL_CARD_BLUR : COL_CARD_SOLID);
        winBg.setStroke(Math.max(1, dp(context, 1)), COL_HAIRLINE_CARD);
        window.setBackgroundDrawable(winBg);
        window.clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND);
        if (Build.VERSION.SDK_INT >= 31 && hasBlur) {
            try {
                window.setBackgroundBlurRadius(80);
            } catch (Throwable ignored) {
            }
        }
    }

    /** Formats relative recall age in calm Russian copy. */
    static String formatAgeRu(long ageSec) {
        if (ageSec < 2L) {
            return "только что";
        }
        return ageSec + " сек назад";
    }

    /** Extracts the first {@code http://} or {@code https://} URL from text, or empty string. */
    static String extractFirstUrl(String text) {
        if (TextUtils.isEmpty(text)) {
            return "";
        }
        Matcher m = URL_PATTERN.matcher(text);
        if (m.find()) {
            String url = m.group();
            while (url.length() > 8 && (url.endsWith(".") || url.endsWith(",") || url.endsWith(";"))) {
                url = url.substring(0, url.length() - 1);
            }
            return url;
        }
        return "";
    }

    /**
     * Builds a clean desktop handoff payload ({@code title}, {@code text}, {@code url})
     * from shared text, typed prompt, and/or last reply.
     */
    static HandoffPayload buildHandoffPayload(
            String sharedText, String prompt, String lastReply, String explicitTitle) {
        String sh = sharedText != null ? sharedText.trim() : "";
        String pr = prompt != null ? prompt.trim() : "";
        String rep = lastReply != null ? lastReply.trim() : "";

        String url = extractFirstUrl(sh);
        if (url.isEmpty()) {
            url = extractFirstUrl(pr);
        }
        if (url.isEmpty()) {
            url = extractFirstUrl(rep);
        }

        StringBuilder body = new StringBuilder();
        if (!sh.isEmpty()) {
            body.append(sh);
        }
        if (!pr.isEmpty() && !pr.equals(sh)) {
            if (body.length() > 0) {
                body.append("\n\n");
            }
            body.append(pr);
        }
        if (body.length() == 0 && !rep.isEmpty()) {
            body.append(rep);
        }
        String text = body.toString().trim();

        String title = explicitTitle != null ? explicitTitle.trim() : "";
        if (title.isEmpty()) {
            String firstLine = text;
            int nl = firstLine.indexOf('\n');
            if (nl >= 0) {
                firstLine = firstLine.substring(0, nl).trim();
            }
            if (firstLine.isEmpty()) {
                title = "С телефона";
            } else if (firstLine.length() > 64) {
                title = firstLine.substring(0, 63) + "…";
            } else {
                title = firstLine;
            }
        }
        return new HandoffPayload(title, text, url);
    }

    /**
     * Strips any {@code [[spotlight:x,y,w,h|caption]]} marker from reply text
     * so raw coordinates never show in the card, returning the clean text and
     * parsed {@link SpotlightSpec} when valid.
     */
    static ParsedReply parseReplySpotlight(String raw) {
        if (TextUtils.isEmpty(raw)) {
            return new ParsedReply("", null);
        }
        int start = raw.indexOf(SPOTLIGHT_PREFIX);
        if (start < 0) {
            return new ParsedReply(raw, null);
        }
        String before = raw.substring(0, start).trim();
        int innerStart = start + SPOTLIGHT_PREFIX.length();
        int end = raw.indexOf(SPOTLIGHT_SUFFIX, innerStart);
        if (end < 0) {
            return new ParsedReply(before, null);
        }
        String inner = raw.substring(innerStart, end).trim();
        String after = raw.substring(end + SPOTLIGHT_SUFFIX.length()).trim();
        String clean = after.isEmpty() ? before : (before.isEmpty() ? after : (before + "\n" + after));

        SpotlightSpec spec = parseSpotlightSpec(inner);
        return new ParsedReply(clean, spec);
    }

    private static SpotlightSpec parseSpotlightSpec(String inner) {
        if (TextUtils.isEmpty(inner)) {
            return null;
        }
        String coords = inner;
        String caption = "";
        int bar = inner.indexOf('|');
        if (bar >= 0) {
            coords = inner.substring(0, bar).trim();
            caption = inner.substring(bar + 1).trim();
        }
        String[] parts = coords.split(",");
        if (parts.length < 4) {
            return null;
        }
        try {
            float x = Float.parseFloat(parts[0].trim());
            float y = Float.parseFloat(parts[1].trim());
            float w = Float.parseFloat(parts[2].trim());
            float h = Float.parseFloat(parts[3].trim());
            if (!Float.isFinite(x) || !Float.isFinite(y)
                    || !Float.isFinite(w) || !Float.isFinite(h)) {
                return null;
            }
            if (w <= 0.01f || h <= 0.01f) {
                return null;
            }
            x = Math.max(0f, Math.min(0.96f, x));
            y = Math.max(0f, Math.min(0.96f, y));
            w = Math.max(0.04f, Math.min(1f, w));
            h = Math.max(0.03f, Math.min(1f, h));
            if (caption.length() > 64) {
                caption = caption.substring(0, 64);
            }
            return new SpotlightSpec(x, y, w, h, caption);
        } catch (NumberFormatException ignored) {
            return null;
        }
    }

    /**
     * Creates a calm pill button matching the dark-ember surface system:
     * filled Ember CTA ({@code primary = true}) or soft translucent ghost pill.
     */
    static TextView makeActionChip(
            Context context, String label, boolean primary, Runnable onClick) {
        TextView btn = new TextView(context);
        btn.setText(label);
        btn.setGravity(Gravity.CENTER);
        btn.setIncludeFontPadding(false);
        btn.setSingleLine(true);
        btn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13.5f);
        btn.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        btn.setTextColor(primary ? COL_DARK_INK : COL_TEXT_PRIMARY);
        btn.setPadding(dp(context, 14), dp(context, 8), dp(context, 14), dp(context, 8));
        btn.setMinimumHeight(dp(context, 36));

        GradientDrawable bg = new GradientDrawable();
        bg.setCornerRadius(dpf(context, 18));
        if (primary) {
            bg.setColor(COL_EMBER_CTA);
        } else {
            bg.setColor(COL_GHOST_CHIP);
            bg.setStroke(Math.max(1, dp(context, 1)), COL_GHOST_BORDER);
        }
        btn.setBackground(bg);
        if (onClick != null) {
            btn.setOnClickListener(v -> onClick.run());
        }
        return btn;
    }

    /** Creates a compact full-width Ember pill CTA for the recall card. */
    static TextView makeFullWidthEmberCta(Context context, String label, Runnable onClick) {
        TextView btn = new TextView(context);
        btn.setText(label);
        btn.setGravity(Gravity.CENTER);
        btn.setIncludeFontPadding(false);
        btn.setSingleLine(true);
        btn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f);
        btn.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        btn.setTextColor(COL_DARK_INK);
        btn.setMinimumHeight(dp(context, 46));

        GradientDrawable bg = new GradientDrawable();
        bg.setCornerRadius(dpf(context, 23));
        bg.setColor(COL_EMBER_CTA);
        btn.setBackground(bg);
        if (onClick != null) {
            btn.setOnClickListener(v -> onClick.run());
        }
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(context, 46));
        btn.setLayoutParams(lp);
        return btn;
    }

    static int dp(Context context, float value) {
        return Math.round(dpf(context, value));
    }

    static float dpf(Context context, float value) {
        return TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, value, context.getResources().getDisplayMetrics());
    }
}
