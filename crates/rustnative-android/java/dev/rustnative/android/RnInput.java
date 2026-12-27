package dev.rustnative.android;

import android.content.Context;
import android.graphics.Matrix;
import android.graphics.Rect;
import android.text.InputType;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewConfiguration;
import android.view.ViewTreeObserver;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.CursorAnchorInfo;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;
import java.lang.ref.WeakReference;

/**
 * An input method for a custom text target (`input/text.rs`): a focused
 * framework view that is not a native text field — a canvas a text editor
 * draws, say. The soft keyboard's composition and commits arrive as
 * {@link RnBridge#nativeText}; the platform's own text fields keep theirs.
 */
final class RnInput extends BaseInputConnection implements ViewTreeObserver.OnPreDrawListener {
    static final int COMPOSE = 1;
    static final int COMMIT = 2;
    static final int CANCEL = 3;

    /** The connection being typed through. */
    static WeakReference<RnInput> current = new WeakReference<>(null);

    private final View view;
    private final RnViews.Tag tag;
    /** What the input method is composing; empty while it is not. */
    private String composed = "";
    /** The view's {@link RnViews.Tag#ended} when that was said. */
    private int said;
    /** What says a frame is about to be drawn, while the input method follows the caret. */
    ViewTreeObserver watched;
    /** What the input method was last told of the caret. */
    CursorAnchorInfo told;

    RnInput(View view, RnViews.Tag tag) {
        super(view, false);
        this.view = view;
        this.tag = tag;
    }

    /** The connection a framework view offers while it is a text target. */
    static InputConnection connect(View view, EditorInfo info) {
        RnViews.Tag tag = RnViews.tagOf(view);
        if (tag == null || !view.isFocused()) {
            return null;
        }
        info.inputType = InputType.TYPE_CLASS_TEXT;
        info.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN;
        RnInput input = new RnInput(view, tag);
        current = new WeakReference<>(input);
        return input;
    }

    /**
     * Where {@code view} draws the caret, in its own pixels: an input method
     * puts its candidate list beside it (L6-F66).
     */
    static void caret(View view, int left, int top, int right, int bottom) {
        RnViews.Tag tag = RnViews.tagOf(view);
        if (tag == null) {
            return;
        }
        tag.caret = new float[] {left, top, right, bottom};
        RnInput input = current.get();
        if (input != null && input.view == view && input.watched != null) {
            input.tellCaret();
        }
    }

    /** What an input method is told of {@code view}'s caret (null: no caret was given). */
    static CursorAnchorInfo anchor(View view) {
        RnViews.Tag tag = RnViews.tagOf(view);
        if (tag == null || tag.caret == null) {
            return null;
        }
        float[] caret = tag.caret;
        int[] at = new int[2];
        view.getLocationOnScreen(at);
        Matrix toScreen = new Matrix();
        toScreen.setTranslate(at[0], at[1]);
        Rect seen = new Rect();
        boolean visible = view.getLocalVisibleRect(seen) && caret[2] >= seen.left
            && caret[2] <= seen.right && caret[1] < seen.bottom && caret[3] > seen.top;
        // The end of the composed text is where typing goes on.
        return new CursorAnchorInfo.Builder()
            .setMatrix(toScreen)
            .setInsertionMarkerLocation(caret[2], caret[1], caret[3], caret[3],
                visible ? CursorAnchorInfo.FLAG_HAS_VISIBLE_REGION
                    : CursorAnchorInfo.FLAG_HAS_INVISIBLE_REGION)
            .build();
    }

    /** Tells the input method where the caret is, if that is not what it was last told. */
    private void tellCaret() {
        CursorAnchorInfo now = anchor(view);
        InputMethodManager manager = (InputMethodManager)
            view.getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (now != null && manager != null && !now.equals(told)) {
            told = now;
            manager.updateCursorAnchorInfo(view, now);
        }
    }

    /**
     * Follows the caret as the view itself moves (a scroll, the keyboard
     * opening), before each frame, while the input method watches it. With
     * nobody watching no frame does anything.
     */
    private void watch(boolean on) {
        if (on == (watched != null)) {
            return;
        }
        if (!on) {
            // One observer hands its listeners to the next as a view moves.
            (watched.isAlive() ? watched : view.getViewTreeObserver()).removeOnPreDrawListener(this);
            watched = null;
            return;
        }
        watched = view.getViewTreeObserver();
        watched.addOnPreDrawListener(this);
    }

    @Override
    public boolean onPreDraw() {
        if (current.get() != this || !view.isFocused()) {
            // The system does not close every connection it leaves.
            watch(false);
        } else {
            tellCaret();
        }
        return true;
    }

    @Override
    public void closeConnection() {
        watch(false);
        super.closeConnection();
    }

    @Override
    public boolean requestCursorUpdates(int mode) {
        watch((mode & CURSOR_UPDATE_MONITOR) != 0);
        if ((mode & CURSOR_UPDATE_IMMEDIATE) != 0) {
            told = null;
            tellCaret();
        }
        return true;
    }

    @Override
    public boolean requestCursorUpdates(int mode, int filter) {
        // The filter asks for less than is told; the caret is all there is.
        return requestCursorUpdates(mode);
    }

    /**
     * A touch that nothing inside {@code view} took. A tap gives a text
     * target the focus and shows the keyboard, as it does for a field, also
     * one the person had put away; a finger that went further than a tap's
     * does drags, scrolls or draws. Whether the touch was for a text target:
     * nothing else here can take the focus in touch mode.
     */
    static boolean touched(View view, MotionEvent event) {
        RnViews.Tag tag = RnViews.tagOf(view);
        if (tag == null || !view.isFocusableInTouchMode()) {
            return false;
        }
        int action = event.getActionMasked();
        if (action == MotionEvent.ACTION_DOWN) {
            tag.downX = event.getX();
            tag.downY = event.getY();
            tag.tapping = true;
        } else if (action == MotionEvent.ACTION_CANCEL
            || action == MotionEvent.ACTION_POINTER_DOWN
            || Math.hypot(event.getX() - tag.downX, event.getY() - tag.downY)
                > ViewConfiguration.get(view.getContext()).getScaledTouchSlop()) {
            tag.tapping = false;
        }
        if (action == MotionEvent.ACTION_UP && tag.tapping) {
            tag.tapping = false;
            if (!view.isFocused()) {
                view.requestFocus();
            }
            // A component that heard of the focus may have moved it on.
            if (view.isFocused()) {
                show(view);
            }
        }
        return true;
    }

    /** Shows the soft keyboard for {@code view}, which the person tapped, and says so. */
    private static void show(View view) {
        InputMethodManager manager = (InputMethodManager)
            view.getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (manager != null) {
            manager.showSoftInput(view, 0);
            RnViews.report(RnViews.tagOf(view), Rn.EV_KEYBOARD, 0, 0, null);
        }
    }

    /** Gives {@code view}, which has the focus now, a connection of its own (Rust calls it). */
    static void focused(View view) {
        InputMethodManager manager = (InputMethodManager)
            view.getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (manager != null) {
            manager.restartInput(view);
        }
    }

    /**
     * Gives {@code view} a new connection, if it is the one being typed in.
     * What its connections were composing has ended and is not theirs to give
     * any more: each finishes when the system closes it, which may be after
     * the focus is back here (L6-F67).
     */
    static void restart(View view) {
        RnViews.Tag tag = RnViews.tagOf(view);
        if (tag != null) {
            tag.ended++;
        }
        InputMethodManager manager = (InputMethodManager)
            view.getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (manager != null) {
            manager.restartInput(view);
        }
    }

    /** Hides the soft keyboard. */
    static void hide(View view) {
        InputMethodManager manager = (InputMethodManager)
            view.getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (manager != null) {
            manager.hideSoftInputFromWindow(view.getWindowToken(), 0);
        }
    }

    @Override
    public boolean setComposingText(CharSequence text, int newCursorPosition) {
        composed = text.toString();
        said = tag.ended;
        // In code points, as `Composition::Updated` counts, not UTF-16 units.
        int end = composed.codePointCount(0, composed.length());
        RnBridge.nativeText(tag.window, tag.tag, COMPOSE, composed, newCursorPosition > 0 ? end : 0);
        return true;
    }

    @Override
    public boolean commitText(CharSequence text, int newCursorPosition) {
        composed = "";
        RnBridge.nativeText(tag.window, tag.tag, COMMIT, text.toString(), text.length());
        return true;
    }

    @Override
    public boolean finishComposingText() {
        // The composing text stays as it is, now ordinary text: a keyboard
        // does this when the person taps elsewhere in the text, or goes on.
        String text = said == tag.ended ? composed : "";
        composed = "";
        // With none left (or none ever) this ends a session that has nothing
        // to give; core drops it when there is no session.
        RnBridge.nativeText(tag.window, tag.tag, text.isEmpty() ? CANCEL : COMMIT, text,
            text.length());
        return true;
    }

    @Override
    public boolean deleteSurroundingText(int before, int after) {
        // A backspace with nothing composing: the key the target hears.
        for (int i = 0; i < before; i++) {
            view.dispatchKeyEvent(new android.view.KeyEvent(android.view.KeyEvent.ACTION_DOWN,
                android.view.KeyEvent.KEYCODE_DEL));
            view.dispatchKeyEvent(new android.view.KeyEvent(android.view.KeyEvent.ACTION_UP,
                android.view.KeyEvent.KEYCODE_DEL));
        }
        return true;
    }
}
