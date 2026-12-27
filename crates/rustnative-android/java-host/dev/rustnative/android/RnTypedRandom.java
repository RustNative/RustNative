package dev.rustnative.android;

import java.util.ArrayList;
import java.util.List;
import java.util.Random;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Random work of a keyboard, done to a component through {@link RnTyped} and
 * to a plain text beside it, as an {@code EditText} would hold it: the
 * component must end with that text. The same runs each time.
 */
final class RnTypedRandom {
    /** About a second. */
    private static final int RUNS = 30_000;
    private static final Pattern CHARACTER = Pattern.compile("\\X");
    /** Letters, a word, spaces, and characters of many units, also in parts. */
    private static final String[] BITS = {
        "a", "b", "word", " ", "  ", "longerword ", "e\u0301", "\u0301", "\uD83D\uDE00",
        "\uD83D\uDC68\u200D\uD83D\uDC69\u200D\uD83D\uDC67", "\uD83C\uDDEB\uD83C\uDDF7",
        "\uD83C\uDDEB", "\uD83D\uDC4B\uD83C\uDFFD", "\uD55C", "\u1112\u1161", "\u200D",
    };

    private final Random random;
    private final StringBuilder done = new StringBuilder();
    private final RnTyped.Shared shared = new RnTyped.Shared();
    private final RnTyped typed = new RnTyped(this::hears, shared);
    /** The component's text, and what is composed at its end. */
    private String text = "";
    private String composed = "";
    /** The text as it should be, with what is composed. */
    private String expected = "";

    private RnTypedRandom(int seed) {
        random = new Random(seed);
    }

    /** Whether every run ends as it should; says of the first that does not. */
    static boolean agrees() {
        for (int seed = 0; seed < RUNS; seed++) {
            RnTypedRandom run = new RnTypedRandom(seed);
            String wrong = run.run();
            if (wrong != null) {
                System.out.println("FAIL random run " + seed + ", " + wrong + ": expected "
                    + run.expected + ", found " + run.text + run.composed + " after" + run.done);
                return false;
            }
        }
        return true;
    }

    /** The component, whose Backspace removes a character as a person counts. */
    private void hears(int step, String said, int count) {
        switch (step) {
            case RnTyped.COMPOSE:
                composed = said;
                break;
            case RnTyped.COMMIT:
                text += said;
                composed = "";
                break;
            case RnTyped.CANCEL:
                composed = "";
                break;
            case RnTyped.BACKSPACE:
                List<Integer> ends = ends(text);
                int left = ends.size() - 1 - count;
                text = text.substring(0, left < 0 ? 0 : ends.get(left));
                break;
            default:
                break;
        }
    }

    /** Where each character of {@code text} ends, and 0. */
    private static List<Integer> ends(String text) {
        List<Integer> ends = new ArrayList<>(List.of(0));
        Matcher characters = CHARACTER.matcher(text);
        while (characters.find()) {
            ends.add(characters.end());
        }
        return ends;
    }

    private String bit() {
        return BITS[random.nextInt(BITS.length)];
    }

    /** What is wrong, or null. */
    private String run() {
        if (random.nextInt(3) == 0) {
            // Close to the most that is kept.
            expected = "x".repeat(80 + random.nextInt(19));
            typed.commit(expected);
        }
        for (int steps = 3 + random.nextInt(12); steps > 0; steps--) {
            String told = typed.text();
            if (!expected.endsWith(told)) {
                return "told of what is not there";
            }
            // What is kept may start with an accent of the character before,
            // which a Backspace then takes as a whole (docs/android.md).
            int known = expected.length() - told.length();
            if (!ends(expected).contains(known) || !ends(text).contains(text.length()
                    - (told.length() - composed.length()))) {
                return null;
            }
            String wrong = step(told);
            if (wrong != null || !expected.equals(text + composed)) {
                return wrong == null ? "another text" : wrong;
            }
        }
        return null;
    }

    private String step(String told) {
        String base = expected.substring(0, expected.length() - composed.length());
        String after = composed;
        String kept = told.substring(0, told.length() - composed.length());
        String said = random.nextBoolean() ? bit() : bit() + bit();
        switch (random.nextInt(9)) {
            case 0:
            case 1:
                done.append(" commit(").append(said).append(')');
                typed.commit(said);
                expected = base + said;
                return null;
            case 2:
            case 3:
                done.append(" compose(").append(said).append(')');
                typed.compose(said, true);
                expected = base + said;
                return null;
            case 4:
                done.append(" finish");
                typed.finish();
                return null;
            case 5:
                int units = random.nextInt(kept.length() + 1);
                done.append(" delete(").append(units).append(')');
                typed.delete(units, 0);
                expected = base.substring(0, whole(base, base.length() - units)) + after;
                return null;
            case 6:
                int points = random.nextInt(kept.codePointCount(0, kept.length()) + 1);
                done.append(" deleteCodePoints(").append(points).append(')');
                typed.deleteCodePoints(points, 0);
                expected = base.substring(0, base.offsetByCodePoints(base.length(), -points)) + after;
                return null;
            case 7:
                done.append(" press");
                // Core has what is composed, and the caret is elsewhere.
                text += composed;
                composed = "";
                shared.ended++;
                return typed.text().isEmpty() ? null : "told after a press";
            default:
                return place(told, said);
        }
    }

    /** Composes again, or replaces, what is between two places it was told of, or before. */
    private String place(String told, String said) {
        int caret = typed.caret();
        int from = random.nextInt(caret + 1);
        // Mostly up to the caret, and of what it was told.
        if (random.nextInt(4) != 0) {
            from = caret - whole(told, random.nextInt(told.length() + 1), told.length());
        }
        int to = random.nextInt(6) == 0 ? from + random.nextInt(caret - from + 1) : caret;
        boolean replaces = random.nextBoolean();
        done.append(replaces ? " replace(" : " region(").append(from).append(", ").append(to)
            .append(", ").append(said).append(')');
        if (random.nextBoolean()) {
            done.append(" after finish");
            typed.finish();
        }
        String before = expected;
        boolean did = replaces ? typed.replace(from, to, said) : typed.composeAgain(from, to);
        if (did) {
            if (!replaces) {
                typed.compose(said, true);
            }
            if (to != caret || caret - from > before.length()) {
                return "changed a place it does not know";
            }
            int at = before.length() - (caret - from);
            expected = before.substring(0, whole(before, at)) + said;
            return null;
        }
        // It knows this one still, also after a cut.
        boolean known = to == caret && typed.caret() - typed.text().length() <= from
            && (replaces || from < caret);
        return known ? "refused a place it knows" : null;
    }

    /** How far before its end {@code text} is cut at {@code at}, by whole pairs. */
    private static int whole(String text, int at, int length) {
        return length - whole(text, at);
    }

    /** {@code at}, or before the surrogate pair it is in the middle of. */
    private static int whole(String text, int at) {
        return at > 0 && at < text.length() && Character.isLowSurrogate(text.charAt(at))
            && Character.isHighSurrogate(text.charAt(at - 1)) ? at - 1 : at;
    }
}
