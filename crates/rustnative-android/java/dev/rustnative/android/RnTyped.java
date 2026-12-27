package dev.rustnative.android;

import android.icu.text.BreakIterator;
import java.util.Locale;

/**
 * What a keyboard typed into a custom text target since the caret there last
 * moved: the text it is told of when it asks, and what its changes of that
 * text are to the component, which has no text of its own to be asked for.
 * The browser's runtime keeps the same (`docs/web/capabilities.md`).
 *
 * <p>The component hears one Backspace for each character that goes, a
 * character being what a person counts as one (an extended grapheme cluster).
 */
final class RnTyped {
    interface Target {
        /** Takes a step for the component ({@link RnBridge#nativeText}). */
        void hears(int step, String text, int count);
    }

    /** What all connections of keyboards to one view share. */
    static final class Shared {
        /** How many times what was composed has ended ({@link RnInput#restart}). */
        int ended;
        /**
         * Whether a keyboard was made to start over ({@link #startsOver}), and
         * neither the text nor the caret has changed since.
         */
        boolean startedOver;
    }

    static final int COMPOSE = 1;
    static final int COMMIT = 2;
    static final int CANCEL = 3;
    static final int BACKSPACE = 4;
    static final int DELETE = 5;

    /**
     * The most that is kept, in UTF-16 units; past it, the word being typed
     * alone ({@link #lastWord}).
     */
    private static final int LONGEST = 99;

    private final Target target;
    private final Shared shared;
    /** What was typed, without what is being composed after it. */
    private String kept = "";
    /** What the input method is composing; empty while it is not. */
    private String composed = "";
    /**
     * How many units before {@link #kept} the keyboard was told of, that are
     * not kept any more: its places in the text still count them.
     */
    private int dropped;
    /** What {@link Shared#ended} was when anything was last done. */
    private int ended;
    /** Whether another connection has taken the place of this one ({@link #close}). */
    private boolean closed;

    RnTyped(Target target, Shared shared) {
        this.target = target;
        this.shared = shared;
        ended = shared.ended;
    }

    /** Takes a step to the component, unless this connection is closed. */
    private void say(int step, String text, int count) {
        if (!closed) {
            // Composing nothing where nothing was, or its end, changes nothing.
            shared.startedOver &= step == CANCEL || step <= COMMIT && text.isEmpty();
            target.hears(step, text, count);
        }
    }

    /** Whatever the keyboard still does through this connection is of no text. */
    void close() {
        closed = true;
    }

    boolean closed() {
        return closed;
    }

    /**
     * Whether a keyboard that was refused a place in the text is to get a new
     * connection. It is not told that it was refused, and puts its text at the
     * caret then: "one two", and "won" for the "one", is "one twowon". So it
     * starts over from a text it knows nothing of. Once only: one that asks
     * for the same again before anything has changed would never end.
     */
    boolean startsOver() {
        if (closed || shared.startedOver) {
            return false;
        }
        shared.startedOver = true;
        return true;
    }

    /**
     * What core ended is not the keyboard's to give any more, and the caret
     * may be elsewhere since. So before anything else is done; the component
     * hears nothing here.
     */
    private void catchUp() {
        if (ended != shared.ended) {
            ended = shared.ended;
            composed = "";
            kept = "";
            dropped = 0;
        }
    }

    /** The text before the caret, as far as it is known. */
    String text() {
        catchUp();
        return kept + composed;
    }

    /** Where the caret is, in the places the keyboard counts by. */
    int caret() {
        catchUp();
        return dropped + kept.length() + composed.length();
    }

    /** Where the composed part starts, in the same places, or -1. */
    int composedAt() {
        catchUp();
        return composed.isEmpty() ? -1 : dropped + kept.length();
    }

    void compose(String text, boolean caretAfter) {
        catchUp();
        composed = text;
        // In code points, as `Composition::Updated` counts, not UTF-16 units.
        say(COMPOSE, text, caretAfter ? text.codePointCount(0, text.length()) : 0);
    }

    void commit(String text) {
        catchUp();
        composed = "";
        say(COMMIT, text, text.length());
        keep(text);
    }

    /**
     * The composing text stays as it is, now ordinary text. With none left
     * (or none ever) this ends a session that has nothing to give; core drops
     * it when there is no session.
     */
    void finish() {
        catchUp();
        if (composed.isEmpty()) {
            say(CANCEL, "", 0);
        } else {
            commit(composed);
        }
    }

    private void keep(String text) {
        kept += text;
        if (kept.length() > LONGEST) {
            int word = lastWord();
            dropped += word;
            kept = kept.substring(word);
        }
    }

    /**
     * Where the last word of what is kept starts, with the spaces after it,
     * or if that alone is too long, the last of its characters that fit.
     * Never in a character, and never at the end: a keyboard that deletes or
     * corrects then would take a part of one, or more than it knows of.
     */
    private int lastWord() {
        BreakIterator characters = BreakIterator.getCharacterInstance(Locale.ROOT);
        characters.setText(kept);
        int end = kept.length();
        int last = end;
        while (last > 0 && kept.charAt(last - 1) == ' ') {
            last--;
        }
        int word = last == 0 ? 0 : kept.lastIndexOf(' ', last - 1) + 1;
        if (!characters.isBoundary(word)) {
            // An accent on the space.
            word = characters.preceding(word);
        }
        if (end - word <= LONGEST) {
            return word;
        }
        int fits = end - LONGEST;
        fits = characters.isBoundary(fits) ? fits : characters.following(fits);
        // One character too long to fit is kept whole.
        return fits < end ? fits : characters.preceding(end);
    }

    /**
     * The caret moved, or the text is another: what was typed is no longer
     * before it. What is being composed still is. Whether there was any.
     */
    boolean startAgain() {
        catchUp();
        shared.startedOver = false;
        if (kept.isEmpty() && dropped == 0) {
            return false;
        }
        kept = "";
        dropped = 0;
        return true;
    }

    /**
     * Deletes {@code before} UTF-16 units before the caret, and before what is
     * composed there, and {@code after} behind it. What is kept goes by its
     * characters. Nobody knows the text past it, nor that after the caret: a
     * character there may have two units (an emoji), so half as many keys, or
     * one more, are what is surely asked for. Of plain letters that is too
     * few, on purpose: a letter that stays can be deleted again, and one that
     * nobody asked to delete is lost. A keyboard asks for that only if it was
     * not told what is kept, or empties the text (Rust bounds it,
     * {@code MOST_KEYS}).
     */
    void delete(int before, int after) {
        catchUp();
        int known = kept.length();
        int unknown = Math.max(0, Math.max(0, before) - known);
        take(Math.max(0, known - Math.max(0, before)), unknown, half(unknown), half(after));
    }

    /** Half of {@code units}, rounded up. */
    private static int half(int units) {
        return units - units / 2;
    }

    /** {@link #delete}, counted in code points: each one is a key past what is kept. */
    void deleteCodePoints(int before, int after) {
        catchUp();
        int asked = Math.max(0, before);
        int unknown = Math.max(0, asked - kept.codePointCount(0, kept.length()));
        int from = unknown > 0 ? 0 : kept.offsetByCodePoints(kept.length(), -asked);
        take(from, unknown, unknown, after);
    }

    /**
     * Deletes what is kept from {@code from} on, {@code unknown} units before
     * all of it, which are {@code keys}, and {@code after} keys behind the caret.
     */
    private void take(int from, int unknown, int keys, int after) {
        if (from == kept.length() && keys == 0 && after <= 0) {
            return;
        }
        String composing = composed;
        if (!composing.isEmpty()) {
            say(CANCEL, "", 0);
        }
        erase(from);
        if (keys > 0) {
            dropped = Math.max(0, dropped - unknown);
            say(BACKSPACE, "", keys);
        }
        if (after > 0) {
            say(DELETE, "", after);
        }
        if (!composing.isEmpty()) {
            compose(composing, true);
        }
    }

    /**
     * Composes again what was typed from {@code start} to {@code end}, as a
     * keyboard does with a word it may still correct. Only up to the caret:
     * the component is not told of a caret in the middle of its text. Whether
     * anything is composed now.
     */
    boolean composeAgain(int start, int end) {
        if (composedAt() == start && caret() == end && !composed.isEmpty()) {
            return true;
        }
        if (!composed.isEmpty()) {
            finish();
        }
        // Of a region that starts before what is kept nobody knows the text, and
        // one that ends past the caret is of a text that was here before.
        int from = Math.max(0, Math.min(start, end)) - dropped;
        if (Math.max(start, end) != caret() || from < 0 || from >= kept.length()) {
            return false;
        }
        from = wholeCharacter(from);
        String text = kept.substring(from);
        erase(from);
        compose(text, true);
        return true;
    }

    /**
     * Puts {@code text} where {@code start} to {@code end} is, if that is all
     * known and ends at the caret. Whether it did; if not, what was composed
     * is ordinary text now, and nothing else is changed.
     */
    boolean replace(int start, int end, String text) {
        // First: as it ends what is composed, what is kept may be cut.
        if (!composeAgain(start, end) && (start != end || end != caret())) {
            return false;
        }
        commit(text);
        return true;
    }

    /** {@code at}, or before the surrogate pair it is in the middle of. */
    private int wholeCharacter(int at) {
        return at > 0 && at < kept.length() && Character.isLowSurrogate(kept.charAt(at))
            && Character.isHighSurrogate(kept.charAt(at - 1)) ? at - 1 : at;
    }

    /**
     * Takes what was typed from {@code at} on away from the component. What
     * is left of a character of which only a part goes is typed again.
     */
    private void erase(int at) {
        int cut = wholeCharacter(at);
        if (cut == kept.length()) {
            return;
        }
        BreakIterator characters = BreakIterator.getCharacterInstance(Locale.ROOT);
        characters.setText(kept);
        int from = characters.isBoundary(cut) ? cut : characters.preceding(cut);
        int gone = 0;
        for (int end = characters.following(from); end != BreakIterator.DONE;
            end = characters.next()) {
            gone++;
        }
        String left = kept.substring(from, cut);
        kept = kept.substring(0, cut);
        say(BACKSPACE, "", gone);
        if (!left.isEmpty()) {
            say(COMMIT, left, left.length());
        }
    }
}
