package android.icu.text;

import java.util.Locale;
import java.util.TreeSet;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * As much of Android's as {@code RnTyped} asks for, for a machine without
 * Android: extended grapheme clusters, as {@code java.util.regex} finds them.
 */
public final class BreakIterator {
    public static final int DONE = -1;
    private static final Pattern CHARACTER = Pattern.compile("\\X");

    private final TreeSet<Integer> boundaries = new TreeSet<>();
    private int at;

    private BreakIterator() {}

    public static BreakIterator getCharacterInstance(Locale locale) {
        return new BreakIterator();
    }

    public void setText(String text) {
        boundaries.clear();
        boundaries.add(0);
        Matcher characters = CHARACTER.matcher(text);
        while (characters.find()) {
            boundaries.add(characters.end());
        }
        at = 0;
    }

    public boolean isBoundary(int offset) {
        return boundaries.contains(offset);
    }

    public int following(int offset) {
        return moveTo(boundaries.higher(offset));
    }

    public int preceding(int offset) {
        return moveTo(boundaries.lower(offset));
    }

    public int next() {
        return following(at);
    }

    private int moveTo(Integer boundary) {
        if (boundary == null) {
            return DONE;
        }
        at = boundary;
        return at;
    }
}
