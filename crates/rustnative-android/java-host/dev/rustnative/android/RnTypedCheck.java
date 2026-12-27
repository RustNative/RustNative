package dev.rustnative.android;

import java.util.ArrayList;
import java.util.List;

/**
 * What {@link RnTyped} keeps and says, on any machine with a JDK
 * ({@code java_rules.rs} runs it): each line that is not as it should be is
 * printed, and then the exit code is 1.
 */
final class RnTypedCheck {
    private static final String FAMILY = "\uD83D\uDC68\u200D\uD83D\uDC69\u200D\uD83D\uDC67";
    private static final String FACE = "\uD83D\uDE00";
    private static final String FLAG = "\uD83C\uDDEB\uD83C\uDDF7";
    private static boolean failed;

    private final List<String> heard = new ArrayList<>();
    private final RnTyped.Shared shared = new RnTyped.Shared();
    private RnTyped typed = connect();

    /** A keyboard's new connection to the same view. */
    private RnTyped connect() {
        return new RnTyped((step, text, count) -> heard.add(switch (step) {
            case RnTyped.COMPOSE -> "compose " + text + " " + count;
            case RnTyped.COMMIT -> "commit " + text;
            case RnTyped.CANCEL -> "cancel";
            case RnTyped.BACKSPACE -> "back " + count;
            case RnTyped.DELETE -> "delete " + count;
            default -> "step " + step;
        }), shared);
    }

    /** One in which {@code text} was typed, and heard. */
    private static RnTypedCheck after(String text) {
        RnTypedCheck check = new RnTypedCheck();
        check.typed.commit(text);
        check.heard.clear();
        return check;
    }

    /** Whether since the last time it said {@code said} and now keeps {@code kept}. */
    private void is(String what, String kept, String... said) {
        same(what + ", heard", List.of(said), heard);
        same(what + ", kept", kept, typed.text());
        heard.clear();
    }

    private static void same(String what, Object expected, Object found) {
        if (!expected.equals(found)) {
            failed = true;
            System.out.println("FAIL " + what + ": expected " + expected + ", found " + found);
        }
    }

    public static void main(String[] arguments) {
        deletions();
        composing();
        ended();
        places();
        replacing();
        refused();
        limits();
        failed |= !RnTypedRandom.agrees();
        System.exit(failed ? 1 : 0);
    }

    private static void deletions() {
        RnTypedCheck one = after("a" + FAMILY);
        one.typed.delete(FAMILY.length(), 0);
        one.is("a character of many units", "a", "back 1");
        one = after("x" + FACE);
        one.typed.delete(1, 0);
        one.is("half a pair", "x", "back 1");
        one = after(FAMILY);
        one.typed.delete(3, 0);
        one.is("a part of a character", FAMILY.substring(0, 5), "back 1",
            "commit " + FAMILY.substring(0, 5));
        one = after("ab");
        one.typed.delete(0, 2);
        one.is("a pair after the caret", "ab", "delete 1");
        one.typed.deleteCodePoints(0, 2);
        one.is("two code points after it", "ab", "delete 2");
        one = after("ab" + FACE + FACE);
        one.typed.deleteCodePoints(3, 0);
        one.is("by code points", "a", "back 3");
        one.typed.deleteCodePoints(5, 0);
        one.is("more of them than are kept", "", "back 1", "back 4");
        // What is kept goes by its characters. Past it nobody knows what is
        // there: two units may be one character, and are one key.
        one = after("a" + FACE);
        one.typed.delete(5, 0);
        one.is("more than is kept", "", "back 2", "back 1");
        one = after("ab" + FACE);
        one.typed.startAgain();
        one.typed.delete(2, 0);
        one.is("a pair that is not known", "", "back 1");
        one.typed.delete(3, 0);
        one.is("a pair and a letter", "", "back 2");
        one.typed.delete(Integer.MAX_VALUE, Integer.MAX_VALUE);
        one.is("all there is", "", "back 1073741824", "delete 1073741824");
        one = after("a".repeat(120));
        one.typed.delete(101, 0);
        one.is("more than is kept past the limit", "", "back 99", "back 1");
        one = after("ab");
        one.typed.compose("c", true);
        one.typed.delete(4, 0);
        one.is("more than is kept, before what is composed", "c", "compose c 1", "cancel",
            "back 2", "back 1", "compose c 1");
    }

    private static void composing() {
        RnTypedCheck one = after("ab");
        one.typed.compose("c", true);
        one.typed.delete(1, 0);
        one.is("a deletion while composing", "ac", "compose c 1", "cancel", "back 1",
            "compose c 1");
        // The component changed its text itself: "a" is not before "c" any more.
        same("started again while composing", true, one.typed.startAgain());
        one.is("what is composed stays", "c");
        same("composed from the start", 0, one.typed.composedAt());
        one.typed.delete(1, 0);
        one.is("and nothing known goes with it", "c", "cancel", "back 1", "compose c 1");
        same("nothing but what is composed", false, one.typed.startAgain());
        one.typed.finish();
        one.is("and then finished", "c", "commit c");
        one = after("a wrd");
        same("a word again", true, one.typed.composeAgain(2, 5));
        one.is("a word again", "a wrd", "back 3", "compose wrd 3");
        same("the same word", true, one.typed.composeAgain(2, 5));
        one.is("the same word", "a wrd");
        // Android takes a place before the text for its start.
        one = after("wrd");
        same("from before the text", true, one.typed.composeAgain(-1, 3));
        one.is("from before the text", "wrd", "back 3", "compose wrd 3");
        one = after("one two");
        same("a word further back", false, one.typed.composeAgain(0, 3));
        one.is("a word further back", "one two");
        same("started again", true, one.typed.startAgain());
        one.is("started again", "");
        same("nothing to start again", false, one.typed.startAgain());
        one = after("");
        one.typed.compose("word", true);
        one.typed.finish();
        one.is("finished", "word", "compose word 4", "commit word");
    }

    /** One in which "word" was composed after "a ", which core has ended. */
    private static RnTypedCheck endedByCore() {
        RnTypedCheck one = after("a ");
        one.typed.compose("word", true);
        one.heard.clear();
        one.shared.ended++;
        return one;
    }

    /**
     * A press or a key moved the caret, or a component ended it: core has what
     * was composed. The connection may still be asked, or finish late.
     */
    private static void ended() {
        RnTypedCheck one = endedByCore();
        one.is("ended by core", "");
        one = endedByCore();
        same("its caret", 0, one.typed.caret());
        one = endedByCore();
        same("nothing composed", -1, one.typed.composedAt());
        one = endedByCore();
        one.typed.finish();
        one.is("the keyboard finishes it afterwards", "", "cancel");
        one = endedByCore();
        one.typed.delete(1, 0);
        one.is("or deletes", "", "back 1");
        one = endedByCore();
        one.typed.deleteCodePoints(1, 0);
        one.is("or deletes a code point", "", "back 1");
        one = endedByCore();
        same("or composes the word again", false, one.typed.composeAgain(2, 6));
        one.is("or composes the word again", "");
        one = endedByCore();
        same("or replaces it", false, one.typed.replace(2, 6, "ward"));
        one.is("or replaces it", "");
        one = endedByCore();
        same("nothing to start again", false, one.typed.startAgain());
        one = endedByCore();
        one.typed.compose("next", true);
        one.is("or goes on", "next", "compose next 4");
        one = endedByCore();
        one.typed.commit("next");
        one.is("or types", "next", "commit next");
    }

    /**
     * The keyboard counts from where it was told the text starts, and goes on
     * so after a cut that it is not told of.
     */
    private static void places() {
        RnTypedCheck one = after("a".repeat(94) + " ");
        one.typed.compose("correctly", true);
        same("before the cut", 95, one.typed.composedAt());
        one.typed.finish();
        one.heard.clear();
        same("the caret after the cut", 104, one.typed.caret());
        same("the word composed again", true, one.typed.composeAgain(95, 104));
        same("where it starts", 95, one.typed.composedAt());
        one.typed.compose("corrected", true);
        one.is("the word composed again", "corrected", "back 9", "compose correctly 9",
            "compose corrected 9");
        same("its own place", true, one.typed.composeAgain(95, 104));
        one.typed.finish();
        one.is("and finished", "corrected", "commit corrected");
        same("from before what is kept", false, one.typed.composeAgain(90, 104));
        one.is("from before what is kept", "corrected");
        same("the start of the text", false, one.typed.composeAgain(-1, 104));
        same("a place further back", false, one.typed.composeAgain(0, 94));
        same("nothing", false, one.typed.composeAgain(104, 104));
        same("past the caret", false, one.typed.composeAgain(110, 120));
        same("to past the caret", false, one.typed.composeAgain(95, 105));
        one.is("nothing is composed", "corrected");
        same("so no place", -1, one.typed.composedAt());
        one.typed.delete(11, 0);
        same("the caret after a deletion", 93, one.typed.caret());
        one.is("a deletion past what is kept", "", "back 9", "back 1");
        same("started again", true, one.typed.startAgain());
        same("the caret of nothing", 0, one.typed.caret());
        same("nothing to start again", false, one.typed.startAgain());
        same("of what is forgotten", false, one.typed.composeAgain(88, 93));
        one.is("of what is forgotten", "");
        // Cut twice.
        one = after("a".repeat(99) + " ");
        one.typed.commit("b".repeat(99) + " ");
        one.typed.commit("c");
        same("after two cuts", 201, one.typed.caret());
    }

    /** As {@code RnInput.startOver}: whether there is a new connection now. */
    private boolean startOver() {
        if (!typed.startsOver()) {
            return false;
        }
        RnTyped old = typed;
        shared.ended++;
        typed = connect();
        old.close();
        return true;
    }

    /**
     * A keyboard is not told that a place was refused. It gets a new
     * connection, once for each state of the text.
     */
    private static void refused() {
        RnTypedCheck one = after("one two");
        same("a word further back", false, one.typed.composeAgain(0, 3));
        RnTyped old = one.typed;
        same("starts over", true, one.startOver());
        // What the keyboard had already sent, or sends before it knows.
        old.compose("won", true);
        old.finish();
        old.commit("won");
        old.delete(3, 3);
        old.deleteCodePoints(3, 3);
        old.composeAgain(0, 3);
        old.replace(0, 0, "won");
        same("nor does it start over", false, old.startsOver());
        one.is("late calls change nothing", "");
        same("a caret from the start", 0, one.typed.caret());
        same("the same region again", false, one.typed.composeAgain(0, 3));
        same("does not start over", false, one.startOver());
        one.typed.finish();
        one.typed.compose("", true);
        one.typed.commit("");
        same("nor after nothing", false, one.startOver());
        one.is("the same connection", "", "cancel", "compose  0", "commit ");
        // It is typed in as any other.
        one.typed.commit("x");
        one.is("typed", "x", "commit x");
        same("not through the old one", false, old.startsOver());
        same("the text changed", true, one.startOver());
        same("and has not since", false, one.startOver());
        one.typed.delete(1, 0);
        same("deleted", true, one.startOver());
        one.typed.compose("y", true);
        same("composed", true, one.startOver());
        one.typed.startAgain();
        same("the caret moved", true, one.startOver());
        // The component changed its text, and the keyboard uses the old places.
        one = after("hello ");
        one.typed.compose("wrd", true);
        one.typed.startAgain();
        one.heard.clear();
        same("an old place", false, one.typed.composeAgain(6, 9));
        one.is("what was composed is typed", "wrd", "commit wrd");
        same("an old place starts over", true, one.startOver());
    }

    /** What Android 14's {@code replaceText} does. */
    private static void replacing() {
        RnTypedCheck one = after("a wrd");
        same("a word replaced", true, one.typed.replace(2, 5, "word"));
        one.is("a word replaced", "a word", "back 3", "compose wrd 3", "commit word");
        same("from its end", true, one.typed.replace(6, 2, "ward"));
        one.is("from its end", "a ward", "back 4", "compose word 4", "commit ward");
        same("at the caret", true, one.typed.replace(6, 6, "s"));
        one.is("at the caret", "a wards", "commit s");
        same("further back", false, one.typed.replace(0, 1, "the"));
        same("past the caret", false, one.typed.replace(2, 9, "the"));
        one.is("further back", "a wards");
        one.typed.compose("x", true);
        one.heard.clear();
        same("further back while composing", false, one.typed.replace(0, 1, "the"));
        one.is("what was composed is typed", "a wardsx", "commit x");
        one.typed.compose("y", true);
        one.heard.clear();
        same("what is composed", true, one.typed.replace(8, 9, "z"));
        one.is("what is composed", "a wardsxz", "commit z");
        one = after("a".repeat(120) + " wrd");
        same("before what is kept", false, one.typed.replace(100, 124, "word"));
        one.is("before what is kept", "wrd");
        same("in what is kept", true, one.typed.replace(121, 124, "word"));
        one.is("in what is kept", "word", "back 3", "compose wrd 3", "commit word");
        // The end of what is composed cuts what is kept.
        one = after("a".repeat(90) + " ");
        one.typed.compose("longerword", true);
        one.heard.clear();
        same("kept until then", false, one.typed.replace(80, 101, "word"));
        one.is("kept until then", "longerword", "commit longerword");
    }

    private static void limits() {
        limit("the last word", "one ".repeat(30) + "word", "word");
        limit("the last word and its space", "one ".repeat(25), "one ");
        limit("a word before spaces", "a".repeat(95) + " word  ", "word  ");
        limit("as much as fits", "a".repeat(99), "a".repeat(99));
        limit("a long word", "a".repeat(120), "a".repeat(99));
        limit("spaces alone", " ".repeat(120), " ".repeat(99));
        limit("whole characters", FAMILY.repeat(20), FAMILY.repeat(12));
        limit("whole flags", FLAG.repeat(30), FLAG.repeat(24));
        limit("a long word after others", "one " + FACE.repeat(60), FACE.repeat(49));
        // The accent is the space's: they are one character.
        limit("a space with an accent", "a".repeat(95) + " \u0301word", " \u0301word");
        // One character is kept whole, whatever its length.
        String tall = "a" + "\u0301".repeat(120);
        limit("one long character", "b" + tall, tall);
        // Typed a letter at a time, it is never cut to nothing.
        RnTypedCheck one = after("");
        for (int letter = 0; letter < 300; letter++) {
            one.typed.commit(letter % 7 == 6 ? " " : "a");
            if (one.typed.text().isEmpty()) {
                same("typed by the letter", "something", "nothing at " + letter);
                break;
            }
        }
    }

    private static void limit(String what, String text, String kept) {
        RnTypedCheck one = after(text);
        one.is(what, kept);
        one.typed.delete(1, 0);
        same(what + ", one Backspace", 1, (int) one.heard.stream()
            .filter(said -> said.equals("back 1")).count());
    }
}
