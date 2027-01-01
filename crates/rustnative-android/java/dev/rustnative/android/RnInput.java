package dev.rustnative.android;

import android.content.Context;
import android.graphics.Matrix;
import android.graphics.Rect;
import android.os.Build;
import android.text.InputType;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewConfiguration;
import android.view.ViewTreeObserver;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.CursorAnchorInfo;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;
import android.view.inputmethod.TextAttribute;
import java.lang.ref.WeakReference;

/**
 * An input method for a custom text target (`input/text.rs`): a focused
 * framework view that is not a native text field — a canvas a text editor
 * draws, say. The soft keyboard's composition and commits arrive as
 * {@link RnBridge#nativeText}; the platform's own text fields keep theirs, a
 * password's among them, so no secret's text is kept or told here.
 * What it is told of the text around the caret is what {@link RnTyped} has.
 */
final class RnInput extends BaseInputConnection implements ViewTreeObserver.OnPreDrawListener {
    /** The connection being typed through. */
    static WeakReference<RnInput> current = new WeakReference<>(null);

    private final View view;
    private final RnViews.Tag tag;
    private final RnTyped typed;
    /** How many batches of changes the input method has open. */
    private int batches;
    /** What says a frame is about to be drawn, while the input method follows the caret. */
    ViewTreeObserver watched;
    /** What the input method was last told of the caret. */
    CursorAnchorInfo told;

    RnInput(View view, RnViews.Tag tag) {
        super(view, false);
        this.view = view;
        this.tag = tag;
        this.typed = new RnTyped(new RnTyped.Target() {
            @Override
            public void hears(int step, String text, int count) {
                RnBridge.nativeText(tag.window, tag.tag, step, text, count);
            }
        }, tag.typing);
    }

    /** The connection a framework view offers while it is a text target. */
    static InputConnection connect(View view, EditorInfo info) {
        RnViews.Tag tag = RnViews.tagOf(view);
        if (tag == null || !view.isFocused()) {
            return null;
        }
        info.inputType = InputType.TYPE_CLASS_TEXT;
        info.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN;
        info.initialSelStart = 0;
        info.initialSelEnd = 0;
        RnInput input = new RnInput(view, tag);
        current = new WeakReference<>(input);
        askAgain(view);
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

    /**
     * The centre key of a remote or a D-pad, pressed or let go on {@code
     * view}, which has the focus: for a text target it is what a tap is, as
     * for a native field. One that went down elsewhere was meant for what
     * had the focus then. Whether the key was for a text target.
     */
    static boolean centred(View view, int code, KeyEvent event) {
        if (code != KeyEvent.KEYCODE_DPAD_CENTER || RnViews.tagOf(view) == null
            || !view.isFocusableInTouchMode()) {
            return false;
        }
        if (event.getAction() == KeyEvent.ACTION_DOWN) {
            event.startTracking();
        } else if (event.isTracking() && !event.isCanceled()) {
            show(view);
        }
        return true;
    }

    /**
     * Shows the soft keyboard for {@code view}, for which the person asked,
     * and says so. Android refuses it while it serves the view no input method:
     * its window has not got the focus, or the keyboard is only starting.
     * The view still wants it then ({@link #askAgain}). A yes to a window
     * without the focus is none to go by: Android 15 forgets the request when
     * the keyboard's last way out ends after it, and tells nobody.
     */
    private static void show(View view) {
        RnViews.Tag tag = RnViews.tagOf(view);
        InputMethodManager manager = (InputMethodManager)
            view.getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (manager != null) {
            tag.wantsKeyboard = !manager.showSoftInput(view, 0) || !view.hasWindowFocus();
            if (!tag.wantsKeyboard) {
                RnViews.report(tag, Rn.EV_KEYBOARD, 0, 0, null);
            }
        }
    }

    /**
     * Asks once more for the keyboard Android refused {@code view}, now that
     * its window has the focus or an input method connects to it. In the
     * looper's next turn: Android serves the view when this one is over.
     */
    static void askAgain(final View view) {
        final RnViews.Tag tag = RnViews.tagOf(view);
        if (tag == null || !tag.wantsKeyboard) {
            return;
        }
        view.post(new Runnable() {
            @Override
            public void run() {
                if (tag.wantsKeyboard) {
                    show(view);
                }
            }
        });
    }

    /**
     * The person does not want the keyboard any more that Android refused
     * {@code view}: the focus or the person left it. Android may have kept
     * the request itself, for when the keyboard has started.
     */
    static void giveUp(View view) {
        RnViews.Tag tag = view == null ? null : RnViews.tagOf(view);
        if (tag != null && tag.wantsKeyboard) {
            tag.wantsKeyboard = false;
            hide(view);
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
     * the focus is back here (L6-F67). {@link RnTyped} sees it by the count.
     */
    static void restart(View view) {
        RnViews.Tag tag = RnViews.tagOf(view);
        if (tag != null) {
            tag.typing.ended++;
        }
        InputMethodManager manager = (InputMethodManager)
            view.getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (manager != null) {
            manager.restartInput(view);
        }
    }

    /**
     * Hides the soft keyboard. The input method manager hides nothing while
     * it serves no view: a keyboard that had only just come when its text
     * target went would stay, over a window with nothing to type in. The
     * window's insets hide it all the same, where there are any (API 30).
     */
    static void hide(View view) {
        InputMethodManager manager = (InputMethodManager)
            view.getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (manager != null) {
            manager.hideSoftInputFromWindow(view.getWindowToken(), 0);
        }
        if (Build.VERSION.SDK_INT >= 30) {
            WindowInsetsController insets = view.getWindowInsetsController();
            if (insets != null) {
                insets.hide(WindowInsets.Type.ime());
            }
        }
    }

    /**
     * Hides the soft keyboard that was shown for a target under {@code root},
     * which has lost the focus (Rust calls it). Not where a person goes on
     * typing in a field: Android has kept the keyboard for that, and it may be
     * one of the screen this application is shown in.
     */
    static void letGo(View root) {
        View focused = root.getRootView().findFocus();
        boolean target = (focused instanceof RnLayout || focused instanceof RnCanvasView)
            && isUnder(focused, root);
        if (focused == null || target || !focused.onCheckIsTextEditor()) {
            hide(root);
        }
    }

    /**
     * The target under {@code root} that the soft keyboard was shown for is
     * gone, and nothing has the focus (Rust calls it). Android hides the
     * keyboard as the view it serves goes, in a turn of its own, but it may
     * have forgotten which that is. It is asked after that turn, if nothing
     * has taken the focus by then and the window has the keyboard still.
     * Before Android 11 it does not say so, and hides none that it serves no
     * view for.
     */
    static void gone(final View root) {
        if (Build.VERSION.SDK_INT < 30) {
            return;
        }
        root.post(new Runnable() {
            @Override
            public void run() {
                WindowInsets insets = root.getRootWindowInsets();
                if (insets != null && insets.isVisible(WindowInsets.Type.ime())
                    && root.getRootView().findFocus() == null) {
                    hide(root);
                }
            }
        });
    }

    private static boolean isUnder(View view, View root) {
        for (Object at = view; at instanceof View; at = ((View) at).getParent()) {
            if (at == root) {
                return true;
            }
        }
        return false;
    }

    /**
     * What was typed in {@code view} is no longer what is before its caret:
     * a key or a press moved it, or the component changed its text.
     */
    static void startAgain(View view) {
        RnInput input = current.get();
        if (input != null && input.view == view && input.typed.startAgain()) {
            input.tellText();
        }
    }

    /**
     * The input method asked to change a text that it may not, or that is not
     * there any more ({@link RnTyped#startsOver}): it gets a new connection,
     * and what it still says through this one goes nowhere.
     */
    private void startOver() {
        if (typed.startsOver()) {
            restart(view);
            // Where the system makes no new one, this goes on, from no text.
            if (current.get() != this) {
                typed.close();
            }
        }
    }

    /** Tells the input method where in the text it may ask for the caret now is. */
    private boolean tellText() {
        if (typed.closed()) {
            return true;
        }
        InputMethodManager manager = (InputMethodManager)
            view.getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (batches == 0 && manager != null) {
            int caret = typed.caret();
            int composed = typed.composedAt();
            manager.updateSelection(view, caret, caret, composed, composed < 0 ? -1 : caret);
        }
        return true;
    }

    @Override
    public boolean beginBatchEdit() {
        batches++;
        return true;
    }

    @Override
    public boolean endBatchEdit() {
        if (batches > 0 && --batches == 0) {
            tellText();
        }
        return batches > 0;
    }

    @Override
    public CharSequence getTextBeforeCursor(int length, int flags) {
        String text = typed.text();
        return text.substring(Math.max(0, text.length() - Math.max(0, length)));
    }

    @Override
    public boolean setComposingText(CharSequence text, int newCursorPosition) {
        typed.compose(text.toString(), newCursorPosition > 0);
        return tellText();
    }

    @Override
    public boolean setComposingRegion(int start, int end) {
        boolean composes = typed.composeAgain(start, end);
        if (!composes && start != end) {
            startOver();
        }
        tellText();
        return composes;
    }

    @Override
    public boolean commitText(CharSequence text, int newCursorPosition) {
        typed.commit(text.toString());
        return tellText();
    }

    /** From Android 14 on: a correction taken from the keyboard, say. */
    @Override
    public boolean replaceText(int start, int end, CharSequence text, int newCursorPosition,
        TextAttribute attribute) {
        boolean replaces = typed.replace(start, end, text.toString());
        if (!replaces) {
            startOver();
        }
        tellText();
        return replaces;
    }

    @Override
    public boolean finishComposingText() {
        // A keyboard does this when the person taps elsewhere in the text, or
        // goes on.
        typed.finish();
        return tellText();
    }

    @Override
    public boolean deleteSurroundingText(int before, int after) {
        typed.delete(before, after);
        return tellText();
    }

    @Override
    public boolean deleteSurroundingTextInCodePoints(int before, int after) {
        typed.deleteCodePoints(before, after);
        return tellText();
    }
}
