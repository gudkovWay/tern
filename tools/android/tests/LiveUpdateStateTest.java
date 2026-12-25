package so.stencil.platform;

import static so.stencil.platform.PushPayloadTest.check;
import static so.stencil.platform.PushPayloadTest.hex;

import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.security.GeneralSecurityException;
import java.util.HashMap;
import java.util.Locale;
import java.util.Map;
import javax.xml.parsers.DocumentBuilderFactory;
import org.w3c.dom.Element;
import org.w3c.dom.NodeList;
import org.json.JSONObject;

/**
 * Host checks of what a live update shows without Android: that a grant pushes a
 * content state only for its own update, that everything shown and the state's
 * place in the order come from its sealed text and never from the members beside
 * it, that a state whose text does not open is dropped and counts for nothing,
 * and that a grant's states show in order, also once the ledger forgot the update
 * for newer notifications.
 */
public final class LiveUpdateStateTest {
    // Between the vector's since and the time its approval expires.
    private static final long NOW = 1794330100;
    // A second grant, holding the same key: only the grant's name tells them apart.
    private static final String OTHER = "other";
    private static final String LABEL = "\"label\":\"omp \u00b7 api\",";

    private static byte[] key;
    private static byte[] nonce;
    private static String grant;
    private static LiveUpdateState.Labels english;

    private LiveUpdateStateTest() {}

    /**
     * {@code args[0]} is the known answer of a content state (activity-v1.json),
     * {@code args[1]} an empty directory for the stores, and
     * {@code args[2]} the generated Android resource tree.
     */
    public static void main(String[] args) throws Exception {
        JSONObject vector = new JSONObject(
                new String(Files.readAllBytes(Paths.get(args[0])), StandardCharsets.UTF_8));
        english = labels(args[2], "values", Locale.ENGLISH);
        key = hex(vector.getString("key_hex"));
        nonce = hex(vector.getString("nonce_hex"));
        grant = vector.getString("grant");
        PushStore keys = keyed(new File(args[1], "live-keys"));
        ownsOnlyItsGrantsUpdate();
        opensTheKnownAnswer(vector);
        showsTheTextNotTheClearMembers(vector, keys);
        asksOnlyWhileTheTextSaysItWaits(vector, keys);
        wordsWhatTheTextLeavesOut(keys);
        wordsFallbacksInFrench(keys, labels(args[2], "values-b+fr", Locale.FRENCH));
        namesTheHostAsTheKeyStoreDoes(new File(args[1], "live-hosts"));
        dropsWhatDoesNotOpen(vector, new File(args[1], "live-dropped"));
        ordersBySealedSeqOnly(new File(args[1], "live-sealed"));
        showsStatesInOrder(new File(args[1], "live-order"));
        keepsItsOrderOnceForgotten(new File(args[1], "live-forgotten"));
        v2MultiAgentWorking(keys);
        v2WaitingQuestionAndDisplayOnlyAsk(keys);
        v2FinishedTurnReceipt(keys);
        v2CompactFormatters();
        v2RejectsUnknownVersionsAndMalformedFields(keys);
        zeroPiiLockscreenNeverLeaksSensitiveFields(keys);
        System.out.println("Android live update checks passed");
    }

    private static LiveUpdateState.Labels labels(String root, String qualifier, Locale locale)
            throws Exception {
        File file = Paths.get(root, qualifier, "stencil_notifications.xml").toFile();
        NodeList nodes = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(file)
                .getElementsByTagName("string");
        Map<String, String> strings = new HashMap<>();
        for (int i = 0; i < nodes.getLength(); i++) {
            Element element = (Element) nodes.item(i);
            String text = element.getTextContent();
            strings.put(element.getAttribute("name"), text.substring(1, text.length() - 1));
        }
        return (key, count) -> String.format(locale, strings.get("live_" + key), count);
    }

    private static LiveUpdateState readState(PushStore keys, String grant, String json, long now) {
        return LiveUpdateState.read(keys, grant, json, now, english);
    }

    private static void wordsFallbacksInFrench(PushStore keys, LiveUpdateState.Labels french)
            throws Exception {
        String remote = "\"message\":\"Keep this exact text\",";
        String plaintext = text(remote, "working", 2, 0, 4);
        String json = beside(seal(grant, plaintext), "finished", 3);
        LiveUpdateState state = LiveUpdateState.read(keys, grant, json, NOW, french);
        check(state.title.equals("2 agents au travail") && state.text.equals("Keep this exact text"),
                "French count fallback did not preserve the remote message: " + state.title);
    }

    private static void ownsOnlyItsGrantsUpdate() {
        check(LiveUpdateState.owns(grant, grant + ".activity"), "a grant's own update was refused");
        String[] foreign = {
            // A pane's notification, what the app posts itself, and another grant's.
            grant + ".pane-12", "pane:12", "other.activity", "x" + grant + ".activity",
            grant + "x.activity", grant, grant + ".", grant + ".activity ",
            grant + ".activity.pane-12", grant + ".Activity", grant + ":activity", ".activity", "",
        };
        for (String id : foreign) {
            check(!LiveUpdateState.owns(grant, id), "a grant's update had the id " + id);
        }
        // Nor does a message of another kind reach the update: its id is no pane's.
        check(!PushPayload.owns(grant, LiveUpdateState.id(grant)),
                "a pushed notification may take the update's place");
    }

    private static void opensTheKnownAnswer(JSONObject vector) throws Exception {
        String id = vector.getString("id");
        String kind = vector.getString("kind");
        String plaintext = vector.getString("plaintext");
        String sealed = vector.getString("sealed");
        check(id.equals(LiveUpdateState.id(grant)) && kind.equals(LiveUpdateState.KIND),
                "the text is sealed under another id or kind than the vector's");
        check(plaintext.equals(PushPayload.open(key, grant, id, kind, sealed)),
                "the known answer does not open to its plaintext");
        check(sealed.equals(seal(grant, plaintext)),
                "the vector's text does not seal to its known answer");
    }

    private static void showsTheTextNotTheClearMembers(JSONObject vector, PushStore keys) {
        // The vector's clear members say: working, 9 of them, since 1, seq 3.
        JSONObject content = vector.getJSONObject("content_state");
        LiveUpdateState state = readState(keys, grant, content.toString(), NOW);
        check(state != null, "the known answer was not read");
        check(state.phase == LiveUpdateState.Phase.WAITING && state.running(),
                "the phase is not the text's");
        check(state.seq == 1794330042000L, "the seq is not the text's, or was cut to 32 bits");
        check(state.since == 1794330000L, "the timer does not count from the text's since");
        check(state.title.equals("omp \u00b7 api"), "the title is not the agent's label");
        check(state.text.equals("Allow edit to src/main.rs?"), "the text is not the message");
        check("q7Jm2xVt0c9RkLwP".equals(state.ask), "the approval was lost");

        // The clear members are not consulted: absent or of other types, the same.
        String sealed = vector.getString("sealed");
        String[] besides = {
            "{\"sealed\":\"" + sealed + "\"}",
            "{\"state\":7,\"working\":\"x\",\"waiting\":null,\"since\":[],\"seq\":\"3\","
                    + "\"sealed\":\"" + sealed + "\"}",
            "{\"later\":[1,{\"a\":null}],\"sealed\":\"" + sealed + "\"}",
        };
        for (String json : besides) {
            LiveUpdateState same = readState(keys, grant, json, NOW);
            check(same != null && said(same).equals(said(state)),
                    "the members beside the text changed what it says: " + json);
        }
    }

    private static void asksOnlyWhileTheTextSaysItWaits(JSONObject vector, PushStore keys)
            throws Exception {
        String waiting = vector.getJSONObject("content_state").toString();
        long expires = new JSONObject(vector.getString("plaintext"))
                .getJSONObject("ask").getLong("expires");
        check(readState(keys, grant, waiting, expires - 1).ask != null,
                "an approval was dropped before it expired");
        check(readState(keys, grant, waiting, expires).ask == null,
                "an expired approval can be answered");

        String ask = "\"message\":\"Allow edit?\",\"ask\":{\"id\":\"a1\",\"expires\":" + expires
                + "},";
        // The members beside the text say an agent waits; the text, that none does.
        for (String phase : new String[] {"working", "finished", "failed"}) {
            LiveUpdateState moved = readState(keys, grant,
                    beside(seal(grant, text(LABEL + ask, phase, 1, 0, 1)), "waiting", 1), NOW);
            check(moved.ask == null, "an agent the text says is " + phase + " can be answered");
            check(moved.text.equals("Allow edit?"), "the message was lost with the approval");
        }
        LiveUpdateState asked = readState(keys, grant,
                beside(seal(grant, text(LABEL + ask, "waiting", 0, 1, 1)), "working", 1), NOW);
        check("a1".equals(asked.ask), "an approval the text waits on cannot be answered");
        LiveUpdateState silent = readState(keys, grant,
                beside(seal(grant, text(LABEL, "waiting", 0, 1, 1)), "waiting", 1), NOW);
        check(silent.ask == null, "a text without an approval asks");
    }

    private static void wordsWhatTheTextLeavesOut(PushStore keys) throws Exception {
        String[][] plain = {
            {"waiting", "Waiting for you"}, {"working", "Working"}, {"finished", "Finished"},
            {"failed", "Stopped with an error"},
        };
        for (String[] phase : plain) {
            LiveUpdateState state = read(keys, text(LABEL, phase[0], 1, 1, 1));
            check(state.title.equals("omp \u00b7 api") && state.text.equals(phase[1]),
                    "a label without a message does not say: " + phase[1]);
        }

        // Without a label the title counts the agents of the phase shown, by the
        // text's numbers: those beside it say 7 of each.
        String message = "\"label\":\"\",\"message\":\"Run tests?\",";
        LiveUpdateState asked = read(keys, text(message, "waiting", 3, 2, 1));
        check(asked.title.equals("2 agents need you") && asked.text.equals("Run tests?"),
                "a message without a label lost its title or its text");
        String bare = "\"label\":null,\"message\":null,";
        String[][] unnamed = {
            {"waiting", "2", "1", "An agent needs you"}, {"working", "2", "0", "2 agents working"},
            {"working", "1", "0", "An agent is working"},
            {"finished", "0", "0", "An agent finished"},
            {"failed", "0", "0", "An agent stopped with an error"},
            // A phase this build does not know reads as working.
            {"paused", "2", "0", "2 agents working"},
        };
        for (String[] row : unnamed) {
            LiveUpdateState state = read(keys,
                    text(bare, row[0], Integer.parseInt(row[1]), Integer.parseInt(row[2]), 1));
            check(state.title.equals(row[3]) && state.text.isEmpty(),
                    "an agent without label or message is not titled: " + row[3]);
        }
        check(!read(keys, text(LABEL, "finished", 0, 0, 1)).running()
                && !read(keys, text(LABEL, "failed", 0, 0, 1)).running()
                && read(keys, text(LABEL, "paused", 1, 0, 1)).running(),
                "a turn that ended is under way, or an unknown phase is not");
    }

    private static void namesTheHostAsTheKeyStoreDoes(File dir) throws Exception {
        PushStore store = keyed(dir);
        // The host calls itself studio; the phone paired it as devbox.
        String studio = text(LABEL, "working", 1, 0, 1).replace("\"host\":\"devbox\"",
                "\"host\":\"studio\"");
        check(read(store, studio).host.equals("devbox"),
                "the host shown is the text's, not the key store's");
        // The text's name for the host is not read at all.
        for (String host : new String[] {"", "\"host\":7,", "\"host\":null,"}) {
            String unnamed = text(LABEL, "working", 1, 0, 1).replace("\"host\":\"devbox\",", host);
            LiveUpdateState state = read(store, unnamed);
            check(state != null && state.host.equals("devbox"),
                    "the text's host changed what shows: " + host);
        }
        // A grant the phone gave no label has none here either.
        store.setKeys(new String[] {grant}, key, new String[] {""});
        check(read(store, studio).host.isEmpty(), "an unlabeled grant was named by its text");
    }

    private static void dropsWhatDoesNotOpen(JSONObject vector, File dir) throws Exception {
        PushStore store = keyed(dir);
        String sealed = vector.getString("sealed");
        String good = text(LABEL, "waiting", 0, 1, 1);
        char flipped = sealed.charAt(40) == 'A' ? 'B' : 'A';
        String[] closed = {
            // Another grant's, another kind's and a pane's notification's.
            seal(OTHER, good),
            PushPayloadTest.seal(key, nonce, grant, LiveUpdateState.id(grant),
                    vector.getString("tampered_kind"), good),
            PushPayloadTest.seal(key, nonce, grant, grant + ".pane-12", LiveUpdateState.KIND, good),
            // Tampered with, cut short, and no payload at all.
            sealed.substring(0, 40) + flipped + sealed.substring(41),
            sealed.substring(0, sealed.length() - 4), "AAAA", "", "not base64url!",
            // Opens, but is not version 1 or 2 of the text with all it must say.
            seal(grant, good.replace("\"v\":1", "\"v\":3")),
            seal(grant, good.replace("\"v\":1", "\"v\":99")),
            seal(grant, good.replace("\"v\":1", "\"v\":0")),
            seal(grant, good.replace("\"state\":\"waiting\",", "")),
            seal(grant, good.replace("\"state\":\"waiting\"", "\"state\":7")),
            seal(grant, good.replace("\"working\":0", "\"working\":true")),
            seal(grant, good.replace("\"waiting\":1,", "")),
            seal(grant, good.replace("\"since\":1794330000,", "")),
            seal(grant, good.replace(",\"seq\":1", "")),
            seal(grant, good.replace("\"seq\":1", "\"seq\":\"1\"")),
            seal(grant, good.replace(LABEL, "\"label\":7,")),
            seal(grant, good.replace(LABEL, "\"ask\":{\"expires\":1794330600},")),
            seal(grant, good.replace(LABEL, "\"ask\":\"a1\",")),
            // The text before it carried the state.
            seal(grant, "{\"v\":1,\"host\":\"devbox\",\"label\":\"omp\",\"message\":\"m\"}"),
            seal(grant, "[1]"),
        };
        // Beside each, clear members that claim to be the newest state there is.
        for (String text : closed) {
            check(readState(store, grant, beside(text, "waiting", Long.MAX_VALUE), NOW)
                    == null, "a state whose text does not open was read: " + text);
        }
        String whole = beside(sealed, "waiting", Long.MAX_VALUE);
        String[] malformed = {
            "", "[]", "not json", "{}",
            whole.replace("\"sealed\":\"" + sealed + "\"", "\"sealed\":null"),
            whole.replace("\"sealed\":\"" + sealed + "\"", "\"sealed\":7"),
            whole.replace("\"sealed\"", "\"text\""),
        };
        for (String json : malformed) {
            check(readState(store, grant, json, NOW) == null,
                    "what has no sealed text was read: " + json);
        }
        check(readState(store, OTHER, whole, NOW) == null,
                "a state was read as another grant's");
        check(readState(store, "unknown", whole, NOW) == null,
                "a state was read for a grant without a key");
        byte[] wrong = key.clone();
        wrong[0] ^= 1;
        PushStore rekeyed = new PushStore(new File(dir, "rekeyed"));
        rekeyed.setKeys(new String[] {grant}, wrong, new String[] {"devbox"});
        check(readState(rekeyed, grant, whole, NOW) == null,
                "a state opened with another key");

        // None of them reached the ledger: nothing was recorded, so the lowest seq
        // still shows.
        check(!new File(dir, "shown").exists(), "a state that was dropped wrote the ledger");
        check(read(store, good).newer(store, grant), "a dropped state held a later one back");
    }

    private static void ordersBySealedSeqOnly(File dir) throws Exception {
        PushStore store = keyed(dir);
        String old = seal(grant, text(LABEL, "waiting", 0, 1, 50));
        String current = seal(grant, text(LABEL, "working", 1, 0, 100));
        String next = seal(grant, text(LABEL, "working", 1, 0, 101));
        check(shows(store, beside(current, "working", 3)), "the first state was dropped");
        // A text the host sealed earlier, replayed under the highest seq there is:
        // it opens, and is as old as it says.
        check(!shows(store, beside(old, "waiting", Long.MAX_VALUE)),
                "an old text was shown for the seq beside it");
        check(!shows(store, beside(current, "working", Long.MAX_VALUE)),
                "the text shown was shown again for the seq beside it");
        // Neither pinned the ledger, and a low seq beside a newer text holds nothing back.
        check(shows(store, beside(next, "working", 0)),
                "the seq beside a replayed text held the next state back");
        check(!new PushStore(dir).advance(grant, LiveUpdateState.id(grant), 101)
                && new PushStore(dir).advance(grant, LiveUpdateState.id(grant), 102),
                "the ledger holds another seq than the last text's");
    }

    private static void showsStatesInOrder(File dir) throws Exception {
        PushStore store = keyed(dir);
        long first = 1794330042000L;
        check(shows(store, at(first)), "the first state was dropped");
        check(!shows(store, at(first)), "a repeated state was shown again");
        check(!shows(store, at(first - 1)), "an older state was shown");
        check(shows(store, at(first + 1)), "a newer state was dropped");
        LiveUpdateState others = readState(store, OTHER,
                beside(seal(OTHER, text(LABEL, "working", 1, 0, 1)), "working", 1), NOW);
        check(others.newer(store, OTHER), "another grant's update shared this one's seq");
        // The update's states numbered far above the notifications', as by the
        // clock: past the ids a grant's seqs are kept for, it is the notifications
        // shown longest ago that are forgotten, and their floor turns away neither
        // a later notification nor the update.
        for (int pane = 0; pane <= PushStore.IDS_PER_GRANT; pane++) {
            check(store.advance(grant, grant + ".pane-" + pane, pane + 1),
                    "a pane's notification shared the update's seq");
        }
        // The process the next message starts reads what this one recorded.
        check(!shows(new PushStore(dir), at(first + 1)),
                "the update's seq was forgotten for a pane's");
        check(shows(new PushStore(dir), at(first + 2)),
                "the notifications' floor turned a newer state away");
    }

    private static void keepsItsOrderOnceForgotten(File dir) throws Exception {
        PushStore store = keyed(dir);
        check(shows(store, at(5)), "the first state was dropped");
        // Numbered with the notifications, and as many of them after it as a
        // grant's seqs are kept for: the update is the one shown longest ago.
        for (int pane = 0; pane < PushStore.IDS_PER_GRANT; pane++) {
            check(store.advance(grant, grant + ".pane-" + pane, 6 + pane),
                    "a notification after the update was dropped");
        }
        // Its seq 5 is the floor: the state it showed, or an older one, stays out.
        check(!shows(store, at(5)), "a forgotten update showed its last state again");
        check(!shows(store, at(4)), "a forgotten update showed an older state");
        check(!shows(new PushStore(dir), at(5)), "the update's floor did not persist");
        check(!store.advance(grant, grant + ".pane-999", 5),
                "a notification as old as the forgotten update was shown");
        // Above it the update shows again, and is remembered again.
        long next = 6 + PushStore.IDS_PER_GRANT;
        check(shows(store, at(next)), "a newer state of a forgotten update was dropped");
        check(!shows(store, at(next)), "a state shown again was not remembered");
        check(store.advance(grant, grant + ".pane-999", next + 1),
                "the update's floor turned a newer notification away");
    }

    private static void v2MultiAgentWorking(PushStore keys) throws Exception {
        // Multi-agent working without explicit title: summarizes agent + subagent counts and
        // lists each agent's model, step, and compact token count.
        String multi = "{\"v\":2,\"host\":\"devbox\",\"label\":\"omp\",\"state\":\"working\","
                + "\"working\":3,\"waiting\":0,\"since\":1794330000,\"seq\":201,"
                + "\"agents\":["
                + "{\"app\":\"omp\",\"vendor\":\"anthropic\",\"model\":\"Opus 4.5\","
                + "\"state\":\"working\",\"since\":1794330000,\"step\":\"editing store.rs\","
                + "\"progress\":62,\"tokens\":182000,\"subs\":2},"
                + "{\"app\":\"codex\",\"vendor\":\"openai\",\"model\":\"GPT-5\","
                + "\"state\":\"working\",\"since\":1794330010,\"step\":\"reviewing diff\","
                + "\"progress\":80,\"tokens\":64000,\"subs\":0}"
                + "]}";
        LiveUpdateState state = read(keys, multi);
        check(state != null, "v2 multi-agent state was not read");
        check(state.phase == LiveUpdateState.Phase.WORKING && state.running(),
                "v2 multi-agent phase was not working");
        check(state.agents.size() == 2, "expected 2 agents, got " + state.agents.size());
        LiveUpdateState.Agent first = state.agents.get(0);
        check("omp".equals(first.app) && "anthropic".equals(first.vendor)
                && "Opus 4.5".equals(first.model) && first.progress == 62
                && first.tokens == 182000L && first.subs == 2,
                "first agent fields did not parse cleanly");
        check(state.leadProgress() == 71,
                "expected aggregate leadProgress 71, got " + state.leadProgress());
        check("3 agents \u00b7 2 subagents".equals(state.title),
                "unexpected multi-agent title: " + state.title);
        check("Opus 4.5: editing store.rs (182k) \u00b7 GPT-5: reviewing diff (64k)"
                .equals(state.text), "unexpected multi-agent text: " + state.text);
        check(state.shortChip == null && state.ask == null,
                "working state should not carry ask or shortChip");

        // Single-agent working with explicit session title and indeterminate progress.
        String single = "{\"v\":2,\"host\":\"devbox\",\"title\":\"Refactor auth\","
                + "\"state\":\"working\",\"working\":1,\"waiting\":0,"
                + "\"since\":1794330000,\"seq\":202,"
                + "\"agents\":["
                + "{\"app\":\"omp\",\"vendor\":\"anthropic\",\"model\":\"Opus 4.5\","
                + "\"state\":\"working\",\"step\":\"editing store.rs\","
                + "\"tokens\":182000,\"subs\":2}"
                + "]}";
        LiveUpdateState one = read(keys, single);
        check(one != null, "v2 single-agent state was not read");
        check("Refactor auth".equals(one.title), "explicit v2 title was lost: " + one.title);
        check("Opus 4.5: editing store.rs \u00b7 182k tok \u00b7 2 subagents".equals(one.text),
                "unexpected single-agent text: " + one.text);
        check(one.leadProgress() == -1,
                "agent without progress should be indeterminate: " + one.leadProgress());
        check(one.agents.get(0).progress == -1, "absent progress should be -1");

        // Agents list is capped at 4 even if more are supplied.
        String five = "{\"v\":2,\"host\":\"devbox\",\"state\":\"working\",\"working\":5,"
                + "\"waiting\":0,\"since\":1794330000,\"seq\":203,\"agents\":["
                + "{\"model\":\"A1\",\"state\":\"working\"},"
                + "{\"model\":\"A2\",\"state\":\"working\"},"
                + "{\"model\":\"A3\",\"state\":\"working\"},"
                + "{\"model\":\"A4\",\"state\":\"working\"},"
                + "{\"model\":\"A5\",\"state\":\"working\"}"
                + "]}";
        LiveUpdateState capped = read(keys, five);
        check(capped != null && capped.agents.size() == 4,
                "agents array should cap at 4, got "
                + (capped == null ? "null" : capped.agents.size()));
    }

    private static void v2WaitingQuestionAndDisplayOnlyAsk(PushStore keys) throws Exception {
        long expires = NOW + 600;
        String question = "{\"v\":2,\"host\":\"devbox\",\"label\":\"omp \u00b7 api\","
                + "\"state\":\"waiting\",\"working\":0,\"waiting\":1,"
                + "\"since\":1794330000,\"seq\":210,"
                + "\"agents\":[{\"app\":\"omp\",\"vendor\":\"anthropic\",\"model\":\"Opus 4.5\","
                + "\"state\":\"waiting\",\"since\":1794330000}],"
                + "\"ask\":{\"id\":\"ask-42\",\"kind\":\"question\","
                + "\"text\":\"Which database should sessions use?\","
                + "\"short\":\"Which DB?\","
                + "\"detail\":\"SQLite keeps one file; Postgres scales out\","
                + "\"scopes\":false,\"options\":[\"SQLite\",\"Postgres\"],"
                + "\"expires\":" + expires + "}}";
        LiveUpdateState state = read(keys, question);
        check(state != null, "v2 waiting question was not read");
        check("ask-42".equals(state.ask), "answerable question id lost: " + state.ask);
        check(state.askInfo != null && state.askInfo.answerable(NOW),
                "askInfo should be answerable before expiry");
        check(!state.askInfo.answerable(expires), "askInfo should not be answerable at expiry");
        check("question".equals(state.askInfo.kind), "unexpected ask kind: " + state.askInfo.kind);
        check(state.askInfo.options.size() == 2
                && "SQLite".equals(state.askInfo.options.get(0))
                && "Postgres".equals(state.askInfo.options.get(1)),
                "ask options did not parse cleanly");
        check("Which DB?".equals(state.shortChip), "unexpected shortChip: " + state.shortChip);
        check("Which database should sessions use?".equals(state.title),
                "waiting title should be ask.text: " + state.title);
        check("Opus 4.5 \u00b7 SQLite keeps one file; Postgres scales out".equals(state.text),
                "unexpected waiting context text: " + state.text);

        // Permission ask with scopes=true and no options falls back cleanly.
        String scoped = "{\"v\":2,\"host\":\"devbox\",\"label\":\"omp \u00b7 api\","
                + "\"state\":\"waiting\",\"working\":0,\"waiting\":1,"
                + "\"since\":1794330000,\"seq\":211,"
                + "\"ask\":{\"id\":\"perm-9\",\"kind\":\"permission\","
                + "\"text\":\"Run cargo test?\",\"short\":\"Allow?\","
                + "\"scopes\":true,\"expires\":" + expires + "}}";
        LiveUpdateState perm = read(keys, scoped);
        check(perm != null && "perm-9".equals(perm.ask) && perm.askInfo.scopes
                && perm.askInfo.options.isEmpty(),
                "scoped permission ask did not parse cleanly");
        check("Allow?".equals(perm.shortChip), "unexpected permission shortChip: " + perm.shortChip);
        check("Run cargo test?".equals(perm.title), "unexpected perm title: " + perm.title);
        check("omp \u00b7 api on devbox".equals(perm.text),
                "unexpected perm fallback text: " + perm.text);

        // Display-only ask (no id, no expires): shows headline + shortChip, NOT answerable!
        String displayOnly = "{\"v\":2,\"host\":\"devbox\",\"label\":\"omp \u00b7 api\","
                + "\"state\":\"waiting\",\"working\":0,\"waiting\":1,"
                + "\"since\":1794330000,\"seq\":212,"
                + "\"ask\":{\"kind\":\"plan\",\"text\":\"Review migration plan\","
                + "\"short\":\"Review plan\",\"options\":[\"Approve\",\"Revise\"]}}";
        LiveUpdateState view = read(keys, displayOnly);
        check(view != null, "display-only v2 ask was dropped");
        check(view.ask == null, "display-only ask must not be answerable");
        check(view.askInfo != null && !view.askInfo.answerable(NOW)
                && "plan".equals(view.askInfo.kind),
                "display-only askInfo state was wrong");
        check("Review plan".equals(view.shortChip),
                "display-only ask should still expose shortChip: " + view.shortChip);
        check("Review migration plan".equals(view.title),
                "display-only ask title wrong: " + view.title);
        check("2 options".equals(view.text),
                "display-only ask options context wrong: " + view.text);

        // Non-empty id without expires is also NOT answerable.
        String noExpiry = "{\"v\":2,\"host\":\"devbox\",\"state\":\"waiting\","
                + "\"working\":0,\"waiting\":1,\"since\":1794330000,\"seq\":213,"
                + "\"ask\":{\"id\":\"no-exp\",\"text\":\"Approve?\"}}";
        LiveUpdateState unexp = read(keys, noExpiry);
        check(unexp != null && unexp.ask == null && !unexp.askInfo.answerable(NOW),
                "ask without expires must not be answerable");

        // Waiting ask when phase is working must NOT be answerable and shortChip must be null.
        String notWaiting = question.replace("\"state\":\"waiting\"", "\"state\":\"working\"");
        LiveUpdateState moved = read(keys, notWaiting);
        check(moved != null && moved.ask == null && moved.shortChip == null,
                "working state must not expose ask or shortChip");
    }

    private static void v2FinishedTurnReceipt(PushStore keys) throws Exception {
        String full = "{\"v\":2,\"host\":\"devbox\",\"title\":\"Refactor auth\","
                + "\"label\":\"omp \u00b7 api\",\"state\":\"finished\","
                + "\"working\":0,\"waiting\":0,\"since\":1794330000,\"seq\":220,"
                + "\"done\":{\"added\":142,\"removed\":38,\"files\":9,"
                + "\"duration_s\":843,\"tokens\":1200000,\"cents\":84}}";
        LiveUpdateState state = read(keys, full);
        check(state != null && !state.running(), "v2 finished state was not read or still running");
        check(state.done != null && state.done.hasMetrics(), "done metrics missing");
        check("Refactor auth".equals(state.title), "unexpected finished title: " + state.title);
        check("+142 \u221238 \u00b7 9 files \u00b7 14m 03s \u00b7 1.2M tok \u00b7 $0.84"
                .equals(state.text), "unexpected finished receipt: " + state.text);

        // Partial metrics omit zero parts cleanly and use singular "1 file".
        String partial = "{\"v\":2,\"host\":\"devbox\",\"label\":\"omp \u00b7 api\","
                + "\"state\":\"finished\",\"working\":0,\"waiting\":0,"
                + "\"since\":1794330000,\"seq\":221,"
                + "\"done\":{\"added\":12,\"removed\":0,\"files\":1,"
                + "\"duration_s\":45,\"tokens\":0,\"cents\":0}}";
        LiveUpdateState part = read(keys, partial);
        check(part != null && "omp \u00b7 api".equals(part.title),
                "partial receipt fell back to wrong title: " + (part == null ? "null" : part.title));
        check("+12 \u00b7 1 file \u00b7 45s".equals(part.text),
                "partial receipt did not omit zero parts: " + part.text);

        // All-zero done object falls back to normal finished formatting.
        String zero = "{\"v\":2,\"host\":\"devbox\",\"label\":\"omp \u00b7 api\","
                + "\"state\":\"finished\",\"working\":0,\"waiting\":0,"
                + "\"since\":1794330000,\"seq\":222,\"done\":{}}";
        LiveUpdateState empty = read(keys, zero);
        check(empty != null && empty.done != null && !empty.done.hasMetrics(),
                "empty done should report hasMetrics() == false");
        check("omp \u00b7 api".equals(empty.title) && "Finished".equals(empty.text),
                "empty done did not fall back to v1 finished wording: " + empty.text);
    }

    private static void v2CompactFormatters() {
        check("450".equals(LiveUpdateState.formatTokens(450)), "formatTokens(450)");
        check("1k".equals(LiveUpdateState.formatTokens(1_000)), "formatTokens(1000)");
        check("1.5k".equals(LiveUpdateState.formatTokens(1_500)), "formatTokens(1500)");
        check("64k".equals(LiveUpdateState.formatTokens(64_000)), "formatTokens(64000)");
        check("182k".equals(LiveUpdateState.formatTokens(182_000)), "formatTokens(182000)");
        check("1.2M".equals(LiveUpdateState.formatTokens(1_200_000)), "formatTokens(1200000)");
        check("12M".equals(LiveUpdateState.formatTokens(12_000_000)), "formatTokens(12000000)");
        check("0s".equals(LiveUpdateState.formatDuration(0)), "formatDuration(0)");
        check("45s".equals(LiveUpdateState.formatDuration(45)), "formatDuration(45)");
        check("2m".equals(LiveUpdateState.formatDuration(120)), "formatDuration(120)");
        check("14m 03s".equals(LiveUpdateState.formatDuration(843)), "formatDuration(843)");
        check("1h".equals(LiveUpdateState.formatDuration(3600)), "formatDuration(3600)");
        check("1h 05m".equals(LiveUpdateState.formatDuration(3900)), "formatDuration(3900)");
        check("$0.00".equals(LiveUpdateState.formatCost(0)), "formatCost(0)");
        check("$0.84".equals(LiveUpdateState.formatCost(84)), "formatCost(84)");
        check("$12.05".equals(LiveUpdateState.formatCost(1205)), "formatCost(1205)");
    }

    private static void v2RejectsUnknownVersionsAndMalformedFields(PushStore keys)
            throws Exception {
        String base = "{\"v\":2,\"host\":\"devbox\",\"state\":\"working\",\"working\":1,"
                + "\"waiting\":0,\"since\":1794330000,\"seq\":230}";
        check(read(keys, base) != null, "minimal v2 payload should be accepted");
        String[] bad = {
            base.replace("\"v\":2", "\"v\":3"),
            base.replace("\"v\":2", "\"v\":99"),
            base.replace("\"v\":2", "\"v\":0"),
            base.replace("\"v\":2", "\"v\":-1"),
            base.replace("}", ",\"title\":7}"),
            base.replace("}", ",\"agents\":\"omp\"}"),
            base.replace("}", ",\"agents\":[7]}"),
            base.replace("}", ",\"agents\":[{\"model\":\"Opus\"}]}"),
            base.replace("}", ",\"agents\":[{\"state\":\"working\",\"progress\":\"half\"}]}"),
            base.replace("}", ",\"done\":42}"),
            base.replace("}", ",\"done\":{\"added\":\"10\"}}"),
            base.replace("}", ",\"ask\":{\"scopes\":\"yes\"}}"),
            base.replace("}", ",\"ask\":{\"options\":[1,2]}}"),
        };
        for (String payload : bad) {
            check(read(keys, payload) == null,
                    "malformed or unsupported v2 payload was accepted: " + payload);
        }
    }

    private static void zeroPiiLockscreenNeverLeaksSensitiveFields(PushStore keys) throws Exception {
        long expires = NOW + 600;
        String sensitive = "{\"v\":2,\"host\":\"prod-workstation\",\"title\":\"p2p-frontend !691 FRONT-1234\","
                + "\"label\":\"agy · p2p-frontend\",\"message\":\"Merge deadbeef into dev for Payscrow?\","
                + "\"state\":\"waiting\",\"working\":2,\"waiting\":1,"
                + "\"since\":1794330000,\"seq\":240,"
                + "\"agents\":[{\"app\":\"agy\",\"vendor\":\"google\",\"model\":\"Gemini\","
                + "\"state\":\"waiting\",\"step\":\"editing appeal_card.vue\"}],"
                + "\"ask\":{\"id\":\"ask-99\",\"kind\":\"permission\","
                + "\"text\":\"Deploy FRONT-1234 deadbeef to prod?\",\"short\":\"!691?\","
                + "\"detail\":\"p2p-frontend secret token\",\"expires\":" + expires + "}}";
        LiveUpdateState state = read(keys, sensitive);
        check(state != null, "sensitive state should parse");
        check(state.workingCount == 2L && state.waitingCount == 1L,
                "counts should be preserved on LiveUpdateState");

        String lockTitle = LiveUpdateState.lockscreenTitle();
        String lockText = state.lockscreenText();
        String lockChip = state.lockscreenShortChip();
        String combined = lockTitle + " " + lockText + " " + lockChip;

        String[] forbidden = {
            "p2p-frontend", "!691", "FRONT-1234", "deadbeef", "Payscrow",
            "appeal_card", "devbox", "prod-workstation", "secret", "Gemini",
        };
        for (String pii : forbidden) {
            check(!combined.contains(pii),
                    "Zero-PII lockscreen leaked '" + pii + "' in: " + combined);
        }
        check("1 ждёт ответа · 2 работают".equals(lockText),
                "unexpected waiting+working lockscreen counter: " + lockText);
        check("Ждёт".equals(lockChip), "unexpected lockscreen chip: " + lockChip);

        String fin = LiveUpdateState.lockscreenText(LiveUpdateState.Phase.FINISHED, 0L, 1L);
        check("1 готов · 1 ждёт ответа".equals(fin),
                "unexpected finished+waiting lockscreen counter: " + fin);
    }

    /** A store in {@code dir} that holds the vector's key for the grant and for OTHER. */
    private static PushStore keyed(File dir) throws IOException {
        byte[] keys = new byte[2 * PushStore.KEY_BYTES];
        System.arraycopy(key, 0, keys, 0, PushStore.KEY_BYTES);
        System.arraycopy(key, 0, keys, PushStore.KEY_BYTES, PushStore.KEY_BYTES);
        PushStore store = new PushStore(dir);
        store.setKeys(new String[] {grant, OTHER}, keys, new String[] {"devbox", "devbox"});
        return store;
    }

    /**
     * The text of host devbox that says {@code phase} with those counts and
     * {@code seq}, after the members {@code more} (label, message, ask; each with
     * its comma).
     */
    private static String text(String more, String phase, int working, int waiting, long seq) {
        return "{\"v\":1,\"host\":\"devbox\"," + more + "\"state\":\"" + phase + "\",\"working\":"
                + working + ",\"waiting\":" + waiting
                + ",\"since\":1794330000,\"at\":1794330042,\"seq\":" + seq + "}";
    }

    /**
     * The content state that carries {@code sealed}, beside clear members that say
     * {@code phase} and {@code seq} and otherwise what no text here says.
     */
    private static String beside(String sealed, String phase, long seq) {
        return "{\"state\":\"" + phase + "\",\"working\":7,\"waiting\":7,\"since\":1,\"at\":2,"
                + "\"seq\":" + seq + ",\"sealed\":\"" + sealed + "\"}";
    }

    /** The grant's content state whose working text is numbered {@code seq}. */
    private static String at(long seq) throws GeneralSecurityException {
        return beside(seal(grant, text(LABEL, "working", 1, 0, seq)), "finished", 3);
    }

    /** What the grant's text {@code plaintext} reads as, beside members that disagree. */
    private static LiveUpdateState read(PushStore keys, String plaintext)
            throws GeneralSecurityException {
        String json = beside(seal(grant, plaintext), "finished", 3);
        return readState(keys, grant, json, NOW);
    }

    /** Whether the grant's content state {@code json} is read and newer in {@code store}. */
    private static boolean shows(PushStore store, String json) throws IOException {
        LiveUpdateState state = readState(store, grant, json, NOW);
        check(state != null, "a state the host sealed was not read");
        return state.newer(store, grant);
    }

    /** Everything {@code state} says, to compare two readings. */
    private static String said(LiveUpdateState state) {
        return state.phase + "|" + state.seq + "|" + state.since + "|" + state.title + "|"
                + state.text + "|" + state.host + "|" + state.ask;
    }

    /** {@code plaintext} sealed as the text of {@code of}'s content state. */
    private static String seal(String of, String plaintext) throws GeneralSecurityException {
        return PushPayloadTest.seal(key, nonce, of, LiveUpdateState.id(of), LiveUpdateState.KIND,
                plaintext);
    }
}
