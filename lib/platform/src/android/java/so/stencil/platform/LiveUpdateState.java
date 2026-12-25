package so.stencil.platform;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Locale;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * What a host's live update says: the text of a content state, the one JSON shape
 * of the states the app shows itself and of those a host pushes.
 *
 * <pre>{"state":"working","working":2,"waiting":0,"since":1794330000,"seq":41,"sealed":"…"}</pre>
 *
 * Only {@code sealed} is read: the text the host sealed with the grant's key, under
 * the id {@code <grant>.activity} and the kind {@code activity} (PushPayload). It
 * says everything shown but the host: the agent's label and message, the approval
 * it asks for, what the host's most urgent agent does, how many agents work and
 * wait, since when (Unix seconds), and the state's number among the grant's. The
 * host shown is the phone's own label for the grant, kept with its key
 * (PushStore), as on pushed notifications: the name the text gives the host is
 * the host's for itself, and is not read.
 *
 * <pre>{"v":1,"host":"devbox","label":"omp · api","message":"Allow edit?",
 * "ask":{"id":"…","expires":1794330600},"state":"waiting","working":1,"waiting":1,
 * "since":1794330000,"seq":1794330042000}</pre>
 *
 * The members beside {@code sealed} repeat the state for a view without the key.
 * Whoever carries the state can change them, so they are not consulted here: a
 * state whose text does not open with the grant's key, or is not version 1 or 2
 * of it, is not that grant's host's. Nothing of it shows and its number counts
 * for nothing.
 *
 * Nothing here needs Android but its org.json: tools/android/test-push.sh runs it
 * on the host JVM with the reference implementation of that package.
 */
final class LiveUpdateState {
    /** The kind the text is sealed as, and of the pushed message that carries a state. */
    static final String KIND = "activity";
    // What follows the grant in the id the text is sealed under, which is also the
    // notification's and the one the grant's seqs are kept under.
    private static final String ID_SUFFIX = ".activity";
    private static final int MAX_AGENTS = 4;
    private static final String SEP = " \u00b7 ";
    private static final String MINUS = "\u2212";

    /** Resolves a display label, independent of the sealed state. */
    interface Labels {
        String get(String key, long count);
    }

    /** What the host's most urgent agent does. */
    enum Phase {
        WORKING("working"),
        WAITING("waiting"),
        FINISHED("finished"),
        FAILED("failed");

        private final String titleKey;
        private final String detailKey;

        Phase(String key) {
            titleKey = key + "_title";
            detailKey = key + "_detail";
        }

        /** The phase {@code state} names; one this build does not know reads as working. */
        private static Phase of(String state) {
            switch (state) {
                case "waiting":
                    return WAITING;
                case "finished":
                    return FINISHED;
                case "failed":
                    return FAILED;
                default:
                    return WORKING;
            }
        }
    }

    /** One agent running on the host in a v2 live update. */
    static final class Agent {
        final String app;
        final String vendor;
        final String model;
        final Phase phase;
        final long since;
        final String step;
        /** Progress percentage 0..=100, or -1 when indeterminate/absent. */
        final int progress;
        /** Token count, or -1 when absent. */
        final long tokens;
        /** Active subagent count, or 0 when absent. */
        final int subs;

        Agent(String app, String vendor, String model, Phase phase, long since, String step,
                int progress, long tokens, int subs) {
            this.app = app;
            this.vendor = vendor;
            this.model = model;
            this.phase = phase;
            this.since = since;
            this.step = step;
            this.progress = progress;
            this.tokens = tokens;
            this.subs = subs;
        }

        /** Most descriptive short name for this agent: model, else app, else vendor. */
        String displayName() {
            if (!model.isEmpty()) {
                return model;
            }
            if (!app.isEmpty()) {
                return app;
            }
            return vendor;
        }
    }

    /** An approval, question, or plan prompt waiting on the user. */
    static final class Ask {
        /** Answer id; empty when display-only (not answerable from the notification). */
        final String id;
        /** "permission", "question", or "plan". */
        final String kind;
        /** Summarized headline of the question or permission request. */
        final String text;
        /** Compact label for the status-bar chip (<=14 chars), empty when absent. */
        final String shortText;
        /** Secondary context or diff stat, empty when absent. */
        final String detail;
        /** Whether a session-scoped approval ("allow-session") is offered. */
        final boolean scopes;
        /** Option button labels for opt:0..opt:N answers; empty for permission asks. */
        final List<String> options;
        /** Unix seconds when the ask expires, or 0 when absent. */
        final long expires;

        Ask(String id, String kind, String text, String shortText, String detail,
                boolean scopes, List<String> options, long expires) {
            this.id = id;
            this.kind = kind;
            this.text = text;
            this.shortText = shortText;
            this.detail = detail;
            this.scopes = scopes;
            this.options = options;
            this.expires = expires;
        }

        /** Whether this ask carries a non-empty id and has not expired as of {@code now}. */
        boolean answerable(long now) {
            return id != null && !id.isEmpty() && expires > 0 && expires > now;
        }
    }

    /** Finished-turn receipt metrics. */
    static final class Done {
        final long added;
        final long removed;
        final long files;
        final long durationS;
        final long tokens;
        final long cents;

        Done(long added, long removed, long files, long durationS, long tokens, long cents) {
            this.added = added;
            this.removed = removed;
            this.files = files;
            this.durationS = durationS;
            this.tokens = tokens;
            this.cents = cents;
        }

        /** Whether at least one receipt metric is non-zero. */
        boolean hasMetrics() {
            return added > 0 || removed > 0 || files > 0 || durationS > 0 || tokens > 0
                    || cents > 0;
        }
    }

    /** What the host's most urgent agent does. */
    final Phase phase;
    /** Number of working agents reported by the sealed payload (non-negative). */
    final long workingCount;
    /** Number of waiting agents reported by the sealed payload (non-negative). */
    final long waitingCount;
    /** The state's number among the grant's: a view never goes back to a lower one. */
    final long seq;
    /** When the phase began, in Unix seconds: where the timer counts from. */
    final long since;
    /** The agent's label; a sentence for the phase when the text names none. */
    final String title;
    /**
     * The agent's message, or the phase in a few words under a label without one;
     * empty when the title already says it all.
     */
    final String text;
    /** The phone's label for the grant's host, from the key store; empty without one. */
    final String host;
    /** The id of the approval that can be answered now; null when there is none. */
    final String ask;
    /** Up to 4 agents reported in v2; empty in v1. */
    final List<Agent> agents;
    /** Structured ask details, or null when the state carries no ask. */
    final Ask askInfo;
    /** Finished-turn receipt metrics, or null when absent. */
    final Done done;
    /** Compact status-bar chip text when waiting with a non-empty ask short label; else null. */
    final String shortChip;

    private LiveUpdateState(Phase phase, long workingCount, long waitingCount, long seq, long since,
            String title, String text, String host, String ask, List<Agent> agents, Ask askInfo,
            Done done, String shortChip) {
        this.phase = phase;
        this.workingCount = Math.max(0L, workingCount);
        this.waitingCount = Math.max(0L, waitingCount);
        this.seq = seq;
        this.since = since;
        this.title = title;
        this.text = text;
        this.host = host;
        this.ask = ask;
        this.agents = agents;
        this.askInfo = askInfo;
        this.done = done;
        this.shortChip = shortChip;
    }

    /**
     * Strict Zero-PII lockscreen title: never exposes host names, repository names,
     * MR/issue identifiers, SHAs, or chat content.
     */
    static String lockscreenTitle() {
        return "Активность";
    }

    /**
     * Strict Zero-PII lockscreen summary built solely from {@code phase},
     * {@code workingCount}, and {@code waitingCount}.
     */
    static String lockscreenText(Phase phase, long workingCount, long waitingCount) {
        long working = Math.max(0L, workingCount);
        long waiting = Math.max(0L, waitingCount);
        switch (phase) {
            case FINISHED:
                if (waiting > 0L) {
                    return "1 готов · " + formatWaitingRu(waiting);
                }
                if (working > 0L) {
                    return "1 готов · " + formatWorkingRu(working);
                }
                return "1 готов";
            case WAITING: {
                long wait = Math.max(1L, waiting);
                if (working > 0L) {
                    return formatWaitingRu(wait) + " · " + formatWorkingRu(working);
                }
                return formatWaitingRu(wait);
            }
            case FAILED:
                if (waiting > 0L) {
                    return "1 требует внимания · " + formatWaitingRu(waiting);
                }
                return "1 требует внимания";
            case WORKING:
            default: {
                long work = Math.max(1L, working);
                if (waiting > 0L) {
                    return formatWaitingRu(waiting) + " · " + formatWorkingRu(work);
                }
                return formatWorkingRu(work);
            }
        }
    }

    /** Strict Zero-PII status-bar chip text while the device is locked. */
    static String lockscreenShortChip(Phase phase) {
        switch (phase) {
            case WAITING:
                return "Ждёт";
            case FINISHED:
                return "Готово";
            case FAILED:
                return "Ошибка";
            case WORKING:
            default:
                return "Работает";
        }
    }

    String lockscreenText() {
        return lockscreenText(phase, workingCount, waitingCount);
    }

    String lockscreenShortChip() {
        return lockscreenShortChip(phase);
    }

    private static String formatWaitingRu(long count) {
        long mod100 = count % 100L;
        long mod10 = count % 10L;
        boolean singular = mod10 == 1L && mod100 != 11L;
        return count + (singular ? " ждёт ответа" : " ждут ответа");
    }

    private static String formatWorkingRu(long count) {
        long mod100 = count % 100L;
        long mod10 = count % 10L;
        boolean singular = mod10 == 1L && mod100 != 11L;
        return count + (singular ? " работает" : " работают");
    }

    /** The id of {@code grant}'s live update. */
    static String id(String grant) {
        return grant + ID_SUFFIX;
    }

    /**
     * Whether {@code id} is the one {@code grant} may push a content state for:
     * its live update's, exactly. So a pushed state reaches no notification of a
     * pane (PushPayload.owns keeps those ids for the other kinds), none the app
     * posted itself and no other grant's.
     */
    static boolean owns(String grant, String id) {
        return id.equals(id(grant));
    }

    /** Whether an agent is under way or waits: the update is live and its timer runs. */
    boolean running() {
        return phase == Phase.WORKING || phase == Phase.WAITING;
    }

    /**
     * Lead/aggregate progress across reporting agents in {@code 0..=100}, or {@code -1}
     * when indeterminate (no agents report progress).
     */
    int leadProgress() {
        if (agents.isEmpty()) {
            return -1;
        }
        int sum = 0;
        int count = 0;
        for (Agent agent : agents) {
            if (agent.progress >= 0) {
                sum += agent.progress;
                count++;
            }
        }
        return count == 0 ? -1 : sum / count;
    }

    /** Formats a token count compactly, e.g. 182000 -> "182k", 1200000 -> "1.2M". */
    static String formatTokens(long tokens) {
        if (tokens < 0) {
            return "";
        }
        if (tokens < 1_000L) {
            return Long.toString(tokens);
        }
        if (tokens < 10_000L) {
            long tenths = (tokens + 50L) / 100L;
            if (tenths >= 100L || tenths % 10L == 0L) {
                return (tenths / 10L) + "k";
            }
            return (tenths / 10L) + "." + (tenths % 10L) + "k";
        }
        if (tokens < 1_000_000L) {
            long k = (tokens + 500L) / 1_000L;
            return k >= 1_000L ? "1M" : k + "k";
        }
        if (tokens < 10_000_000L) {
            long tenths = (tokens + 50_000L) / 100_000L;
            if (tenths >= 100L || tenths % 10L == 0L) {
                return (tenths / 10L) + "M";
            }
            return (tenths / 10L) + "." + (tenths % 10L) + "M";
        }
        if (tokens < 1_000_000_000L) {
            long m = (tokens + 500_000L) / 1_000_000L;
            return m >= 1_000L ? "1B" : m + "M";
        }
        long tenths = (tokens + 50_000_000L) / 100_000_000L;
        if (tenths >= 100L || tenths % 10L == 0L) {
            return (tenths / 10L) + "B";
        }
        return (tenths / 10L) + "." + (tenths % 10L) + "B";
    }

    /** Formats a duration in seconds compactly, e.g. 843 -> "14m 03s". */
    static String formatDuration(long seconds) {
        if (seconds <= 0L) {
            return "0s";
        }
        if (seconds < 60L) {
            return seconds + "s";
        }
        if (seconds < 3600L) {
            long m = seconds / 60L;
            long s = seconds % 60L;
            return s == 0L ? m + "m" : String.format(Locale.US, "%dm %02ds", m, s);
        }
        long h = seconds / 3600L;
        long m = (seconds % 3600L) / 60L;
        return m == 0L ? h + "h" : String.format(Locale.US, "%dh %02dm", h, m);
    }

    /** Formats a cost in cents, e.g. 84 -> "$0.84". */
    static String formatCost(long cents) {
        if (cents <= 0L) {
            return "$0.00";
        }
        return String.format(Locale.US, "$%d.%02d", cents / 100L, cents % 100L);
    }

    /**
     * What the content state {@code json} says of {@code grant}'s host as of
     * {@code now} (Unix seconds), by its text alone; null when that is not the
     * host's: {@code store} has no key for the grant, the state has no
     * {@code sealed}, it does not open with the key as the grant's update, or it is
     * not version 1 of the text with its state, counts, since and seq.
     *
     * An approval can be answered while the text says its agent waits and until it
     * expires.
     */
    static LiveUpdateState read(PushStore store, String grant, String json, long now, Labels labels) {
        PushStore.Key key = store.key(grant);
        if (key == null) {
            return null;
        }
        try {
            String sealed = string(new JSONObject(json), "sealed");
            String plaintext = PushPayload.open(key.key, grant, id(grant), KIND, sealed);
            return plaintext == null ? null : opened(plaintext, key.host, now, labels);
        } catch (JSONException malformed) {
            return null;
        }
    }

    /**
     * Whether this state is newer than the last one {@code grant}'s live update
     * showed, which it then becomes: the ledger of pushed notifications, under the
     * update's id. Only a state that was read gets here, so only a number the host
     * sealed is ever recorded.
     *
     * @throws IOException when it is newer and that cannot be recorded
     */
    boolean newer(PushStore store, String grant) throws IOException {
        return store.advance(grant, id(grant), seq);
    }

    /**
     * The state the text {@code plaintext} says of the host the phone calls
     * {@code host}.
     *
     * @throws JSONException when it is not version 1 of the text
     */
    private static LiveUpdateState opened(String plaintext, String host, long now, Labels labels)
            throws JSONException {
        JSONObject root = new JSONObject(plaintext);
        long version = number(root, "v");
        if (version != 1 && version != 2) {
            throw new JSONException("the text is not version 1 or 2");
        }
        String label = optional(root, "label");
        String message = optional(root, "message");
        Phase phase = Phase.of(string(root, "state"));
        long working = number(root, "working");
        long waiting = number(root, "waiting");
        long since = number(root, "since");
        long seq = number(root, "seq");

        String rawTitle = version >= 2 ? optional(root, "title") : "";
        List<Agent> agents = version >= 2 ? parseAgents(root) : Collections.emptyList();
        Ask askInfo = parseAsk(root, version);
        Done done = version >= 2 ? parseDone(root) : null;

        String ask = (phase == Phase.WAITING && askInfo != null && askInfo.answerable(now))
                ? askInfo.id : null;
        String shortChip = (phase == Phase.WAITING && askInfo != null
                && !askInfo.shortText.isEmpty()) ? askInfo.shortText : null;

        String resolvedTitle;
        String resolvedText;

        if (phase == Phase.WAITING && askInfo != null && !askInfo.text.isEmpty()) {
            resolvedTitle = askInfo.text;
            resolvedText = formatWaitingText(askInfo, agents, label, message, host, labels);
        } else if (phase == Phase.WORKING && !agents.isEmpty()) {
            resolvedTitle = formatWorkingTitle(rawTitle, label, agents, working, labels);
            resolvedText = formatWorkingText(resolvedTitle, agents, message, labels);
        } else if (phase == Phase.FINISHED && done != null && done.hasMetrics()) {
            if (!rawTitle.isEmpty()) {
                resolvedTitle = rawTitle;
            } else if (!label.isEmpty()) {
                resolvedTitle = label;
            } else {
                resolvedTitle = labels.get(phase.titleKey, 0);
            }
            resolvedText = formatReceipt(done);
        } else if (!rawTitle.isEmpty()) {
            resolvedTitle = rawTitle;
            if (!message.isEmpty()) {
                resolvedText = message;
            } else if (!label.isEmpty()) {
                resolvedText = label;
            } else {
                resolvedText = labels.get(phase.detailKey, 0);
            }
        } else if (!label.isEmpty()) {
            resolvedTitle = label;
            resolvedText = message.isEmpty() ? labels.get(phase.detailKey, 0) : message;
        } else {
            if (phase == Phase.WAITING && waiting > 1) {
                resolvedTitle = labels.get("waiting_count", waiting);
            } else if (phase == Phase.WORKING && working > 1) {
                resolvedTitle = labels.get("working_count", working);
            } else {
                resolvedTitle = labels.get(phase.titleKey, 0);
            }
            resolvedText = message;
        }

        return new LiveUpdateState(phase, working, waiting, seq, since, resolvedTitle, resolvedText,
                host, ask, agents, askInfo, done, shortChip);
    }

    private static List<Agent> parseAgents(JSONObject root) throws JSONException {
        if (root.isNull("agents")) {
            return Collections.emptyList();
        }
        Object raw = root.opt("agents");
        if (!(raw instanceof JSONArray)) {
            throw new JSONException("agents is not an array");
        }
        JSONArray array = (JSONArray) raw;
        int count = Math.min(array.length(), MAX_AGENTS);
        if (count == 0) {
            return Collections.emptyList();
        }
        List<Agent> result = new ArrayList<>(count);
        for (int i = 0; i < count; i++) {
            Object entry = array.opt(i);
            if (!(entry instanceof JSONObject)) {
                throw new JSONException("agent entry is not an object");
            }
            JSONObject obj = (JSONObject) entry;
            String app = optional(obj, "app");
            String vendor = optional(obj, "vendor");
            String model = optional(obj, "model");
            Phase phase = Phase.of(string(obj, "state"));
            long since = optionalNumber(obj, "since", 0L);
            String step = optional(obj, "step");
            int progress = -1;
            if (!obj.isNull("progress")) {
                long p = number(obj, "progress");
                progress = p < 0L ? 0 : (p > 100L ? 100 : (int) p);
            }
            long tokens = -1L;
            if (!obj.isNull("tokens")) {
                long t = number(obj, "tokens");
                tokens = t < 0L ? -1L : t;
            }
            long rawSubs = optionalNumber(obj, "subs", 0L);
            int subs = rawSubs <= 0L ? 0 : (int) Math.min(rawSubs, Integer.MAX_VALUE);
            result.add(new Agent(app, vendor, model, phase, since, step, progress, tokens, subs));
        }
        return Collections.unmodifiableList(result);
    }

    private static Ask parseAsk(JSONObject root, long version) throws JSONException {
        if (root.isNull("ask")) {
            return null;
        }
        Object raw = root.opt("ask");
        if (!(raw instanceof JSONObject)) {
            throw new JSONException("ask is not an object");
        }
        JSONObject asked = (JSONObject) raw;
        String id = version == 1 ? string(asked, "id") : optional(asked, "id");
        long expires = optionalNumber(asked, "expires", 0L);
        if (version == 1) {
            return new Ask(id, "permission", "", "", "", false, Collections.emptyList(), expires);
        }
        String kind = normalizeKind(optional(asked, "kind"));
        String text = optional(asked, "text");
        String shortText = optional(asked, "short");
        String detail = optional(asked, "detail");
        boolean scopes = optionalBoolean(asked, "scopes", false);
        List<String> options = parseStringList(asked, "options");
        return new Ask(id, kind, text, shortText, detail, scopes, options, expires);
    }

    private static Done parseDone(JSONObject root) throws JSONException {
        if (root.isNull("done")) {
            return null;
        }
        Object raw = root.opt("done");
        if (!(raw instanceof JSONObject)) {
            throw new JSONException("done is not an object");
        }
        JSONObject d = (JSONObject) raw;
        return new Done(
                nonNegative(optionalNumber(d, "added", 0L)),
                nonNegative(optionalNumber(d, "removed", 0L)),
                nonNegative(optionalNumber(d, "files", 0L)),
                nonNegative(optionalNumber(d, "duration_s", 0L)),
                nonNegative(optionalNumber(d, "tokens", 0L)),
                nonNegative(optionalNumber(d, "cents", 0L)));
    }

    private static String normalizeKind(String raw) {
        if ("question".equals(raw) || "plan".equals(raw)) {
            return raw;
        }
        return "permission";
    }

    private static String formatWaitingText(Ask askInfo, List<Agent> agents, String label,
            String message, String host, Labels labels) {
        String leadModel = "";
        for (Agent agent : agents) {
            if (agent.phase == Phase.WAITING && !agent.displayName().isEmpty()) {
                leadModel = agent.displayName();
                break;
            }
        }
        if (leadModel.isEmpty() && !agents.isEmpty()) {
            leadModel = agents.get(0).displayName();
        }
        if (!askInfo.detail.isEmpty()) {
            return leadModel.isEmpty() ? askInfo.detail : leadModel + SEP + askInfo.detail;
        }
        if (!askInfo.options.isEmpty()) {
            String optCount = plural(askInfo.options.size(), "option");
            return leadModel.isEmpty() ? optCount : leadModel + SEP + optCount;
        }
        if (!leadModel.isEmpty()) {
            return leadModel;
        }
        if (!label.isEmpty() && !host.isEmpty()) {
            return label + " on " + host;
        }
        if (!label.isEmpty()) {
            return label;
        }
        return message.isEmpty() ? labels.get(Phase.WAITING.detailKey, 0) : message;
    }

    private static String formatWorkingTitle(String rawTitle, String label, List<Agent> agents,
            long working, Labels labels) {
        if (!rawTitle.isEmpty()) {
            return rawTitle;
        }
        long agentCount = Math.max(working, agents.size());
        int totalSubs = 0;
        for (Agent agent : agents) {
            totalSubs += agent.subs;
        }
        if (agentCount > 1) {
            String base = agentCount + " agents";
            return totalSubs > 0 ? base + SEP + plural(totalSubs, "subagent") : base;
        }
        if (!label.isEmpty()) {
            return label;
        }
        String lead = agents.get(0).displayName();
        return !lead.isEmpty() ? lead : labels.get(Phase.WORKING.titleKey, 0);
    }

    private static String formatWorkingText(String resolvedTitle, List<Agent> agents,
            String message, Labels labels) {
        if (agents.size() > 1) {
            List<String> entries = new ArrayList<>(agents.size());
            for (Agent agent : agents) {
                String name = agent.displayName();
                String part;
                if (!name.isEmpty() && !agent.step.isEmpty()) {
                    part = name + ": " + agent.step;
                } else if (!name.isEmpty()) {
                    part = name;
                } else {
                    part = agent.step;
                }
                if (agent.tokens > 0) {
                    String tok = formatTokens(agent.tokens);
                    part = part.isEmpty() ? tok : part + " (" + tok + ")";
                }
                if (!part.isEmpty()) {
                    entries.add(part);
                }
            }
            if (!entries.isEmpty()) {
                return join(entries, SEP);
            }
            return message.isEmpty() ? labels.get(Phase.WORKING.detailKey, 0) : message;
        }
        Agent lead = agents.get(0);
        String name = lead.displayName();
        List<String> parts = new ArrayList<>(3);
        if (!lead.step.isEmpty()) {
            if (!name.isEmpty() && !resolvedTitle.contains(name)) {
                parts.add(name + ": " + lead.step);
            } else {
                parts.add(lead.step);
            }
        } else if (!message.isEmpty()) {
            parts.add(message);
        } else if (!name.isEmpty() && !resolvedTitle.contains(name)) {
            parts.add(name);
        }
        if (lead.tokens > 0) {
            parts.add(formatTokens(lead.tokens) + " tok");
        }
        if (lead.subs > 0) {
            parts.add(plural(lead.subs, "subagent"));
        }
        return parts.isEmpty() ? labels.get(Phase.WORKING.detailKey, 0) : join(parts, SEP);
    }

    private static String formatReceipt(Done done) {
        List<String> parts = new ArrayList<>(5);
        if (done.added > 0 && done.removed > 0) {
            parts.add("+" + done.added + " " + MINUS + done.removed);
        } else if (done.added > 0) {
            parts.add("+" + done.added);
        } else if (done.removed > 0) {
            parts.add(MINUS + done.removed);
        }
        if (done.files > 0) {
            parts.add(plural(done.files, "file"));
        }
        if (done.durationS > 0) {
            parts.add(formatDuration(done.durationS));
        }
        if (done.tokens > 0) {
            parts.add(formatTokens(done.tokens) + " tok");
        }
        if (done.cents > 0) {
            parts.add(formatCost(done.cents));
        }
        return join(parts, SEP);
    }

    private static String plural(long count, String singular) {
        return count == 1 ? "1 " + singular : count + " " + singular + "s";
    }

    private static String join(List<String> parts, String separator) {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < parts.size(); i++) {
            if (i > 0) {
                sb.append(separator);
            }
            sb.append(parts.get(i));
        }
        return sb.toString();
    }

    private static long nonNegative(long value) {
        return value < 0L ? 0L : value;
    }

    // org.json's own getters convert between strings and numbers, each
    // implementation its own way: a member of another type is malformed instead.

    private static String string(JSONObject object, String name) throws JSONException {
        Object value = object.opt(name);
        if (!(value instanceof String)) {
            throw new JSONException(name + " is not a string");
        }
        return (String) value;
    }

    private static long number(JSONObject object, String name) throws JSONException {
        Object value = object.opt(name);
        if (!(value instanceof Number)) {
            throw new JSONException(name + " is not a number");
        }
        return ((Number) value).longValue();
    }

    /** The string {@code name}; empty when absent or null. */
    private static String optional(JSONObject object, String name) throws JSONException {
        return object.isNull(name) ? "" : string(object, name);
    }

    private static long optionalNumber(JSONObject object, String name, long fallback)
            throws JSONException {
        return object.isNull(name) ? fallback : number(object, name);
    }

    private static boolean optionalBoolean(JSONObject object, String name, boolean fallback)
            throws JSONException {
        if (object.isNull(name)) {
            return fallback;
        }
        Object value = object.opt(name);
        if (!(value instanceof Boolean)) {
            throw new JSONException(name + " is not a boolean");
        }
        return (Boolean) value;
    }

    private static List<String> parseStringList(JSONObject object, String name)
            throws JSONException {
        if (object.isNull(name)) {
            return Collections.emptyList();
        }
        Object raw = object.opt(name);
        if (!(raw instanceof JSONArray)) {
            throw new JSONException(name + " is not an array");
        }
        JSONArray array = (JSONArray) raw;
        if (array.length() == 0) {
            return Collections.emptyList();
        }
        List<String> list = new ArrayList<>(array.length());
        for (int i = 0; i < array.length(); i++) {
            Object item = array.opt(i);
            if (!(item instanceof String)) {
                throw new JSONException(name + " entry is not a string");
            }
            list.add((String) item);
        }
        return Collections.unmodifiableList(list);
    }
}
