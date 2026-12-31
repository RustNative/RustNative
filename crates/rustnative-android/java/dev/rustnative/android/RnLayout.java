package dev.rustnative.android;

import android.content.Context;
import android.graphics.Rect;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewParent;
import android.view.WindowInsets;
import java.util.ArrayList;
import java.util.List;

/**
 * A container whose children are placed exactly where the portable layout
 * engine put them. Rust computes every rectangle; this view only measures
 * each child at its rectangle's size and lays it out at its position,
 * clipping what overflows.
 *
 * <p>A window's root is an {@code RnLayout} too: it reports its size and
 * insets, and offers every pointer event to the framework first.
 */
public class RnLayout extends ViewGroup {
    /** A child's rectangle, in this container's pixels. */
    static final class Params extends ViewGroup.LayoutParams {
        int x;
        int y;

        Params() {
            super(0, 0);
        }
    }

    long window;
    boolean root;
    /** The content size, when this lays out a scroll container's content. */
    int contentWidth = -1;
    int contentHeight = -1;
    /** What the views under this root are being asked to show. */
    private RnViews.Tag asked;

    public RnLayout(Context context) {
        super(context);
        setClipChildren(true);
        setClipToPadding(true);
    }

    /** Makes this the root the activity Rust numbered {@code window} shows. */
    void becomeRoot(long window) {
        this.window = window;
        this.root = true;
        setOnApplyWindowInsetsListener(new OnApplyWindowInsetsListener() {
            @Override
            public WindowInsets onApplyWindowInsets(View view, WindowInsets insets) {
                RnBridge.nativeInsets(RnLayout.this.window, RnInsets.read(insets));
                return insets;
            }
        });
    }

    /**
     * Places {@code child} at {@code (x, y)} with size {@code width} × {@code height}.
     * One that only moves is not measured again: a text field that is
     * measured scrolls to its caret, so a person who scrolled a list away
     * from its focused field was taken back to it when the list's rows were
     * placed anew.
     */
    static void place(View child, int x, int y, int width, int height) {
        ViewGroup.LayoutParams current = child.getLayoutParams();
        Params params = current instanceof Params ? (Params) current : new Params();
        boolean moves = params.x != x || params.y != y;
        params.x = x;
        params.y = y;
        if (params != current || params.width != width || params.height != height) {
            params.width = width;
            params.height = height;
            child.setLayoutParams(params);
        } else if (moves && child.getParent() != null) {
            child.getParent().requestLayout();
        }
    }

    /** Sets the content size a scroll container scrolls over. */
    static void setContentSize(RnLayout layout, int width, int height) {
        if (layout.contentWidth != width || layout.contentHeight != height) {
            layout.contentWidth = width;
            layout.contentHeight = height;
            layout.requestLayout();
        }
    }

    /** Inserts {@code child} at {@code index} (or at the end), from wherever it is. */
    static void insert(ViewGroup parent, View child, int index) {
        ViewGroup old = (ViewGroup) child.getParent();
        int end = parent.getChildCount() - (old == parent ? 1 : 0);
        int at = index < 0 || index > end ? end : index;
        if (old == parent && parent.indexOfChild(child) == at) {
            return;
        }
        if (!(child.getLayoutParams() instanceof Params)) {
            child.setLayoutParams(new Params());
        }
        if (old instanceof RnLayout && parent instanceof RnLayout && child.isAttachedToWindow()
            && old.getRootView() == parent.getRootView()) {
            ((RnLayout) parent).take((RnLayout) old, child, at);
            return;
        }
        if (old != null) {
            old.removeView(child);
        }
        parent.addView(child, at);
    }

    /**
     * Moves {@code child} here from {@code old} within the window: a view
     * that leaves its window, as {@code removeView} has it do, loses the
     * keyboard and its surface.
     */
    private void take(RnLayout old, View child, int at) {
        boolean focused = child.hasFocus();
        old.detachViewFromParent(child);
        if (focused) {
            // The way to the focused view no longer leads through old;
            // attaching it here says where it leads now.
            old.clearChildFocus(child);
        }
        attachViewToParent(child, at, child.getLayoutParams());
        old.requestLayout();
        old.invalidate();
        requestLayout();
        invalidate();
    }

    /** Takes the focus from a view of {@code root} that is hidden, or in something hidden. */
    static void leaveHidden(ViewGroup root) {
        View focused = root.findFocus();
        for (View at = focused; at != null && at != root; at = (View) at.getParent()) {
            if (at.getVisibility() != VISIBLE) {
                focused.clearFocus();
                return;
            }
        }
    }

    /** Removes {@code child} from whatever holds it. */
    static void detach(View child) {
        ViewGroup parent = (ViewGroup) child.getParent();
        if (parent != null) {
            parent.removeView(child);
        }
    }

    @Override
    protected void onMeasure(int widthSpec, int heightSpec) {
        int width = contentWidth >= 0 ? contentWidth : sized(widthSpec);
        int height = contentHeight >= 0 ? contentHeight : sized(heightSpec);
        if (contentWidth >= 0 && MeasureSpec.getMode(widthSpec) == MeasureSpec.EXACTLY) {
            width = Math.max(width, MeasureSpec.getSize(widthSpec));
        }
        if (contentHeight >= 0 && MeasureSpec.getMode(heightSpec) == MeasureSpec.EXACTLY) {
            height = Math.max(height, MeasureSpec.getSize(heightSpec));
        }
        for (int i = 0; i < getChildCount(); i++) {
            View child = getChildAt(i);
            ViewGroup.LayoutParams params = child.getLayoutParams();
            int childWidth = Math.max(0, params.width);
            int childHeight = Math.max(0, params.height);
            child.measure(MeasureSpec.makeMeasureSpec(childWidth, MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(childHeight, MeasureSpec.EXACTLY));
        }
        setMeasuredDimension(width, height);
    }

    private static int sized(int spec) {
        return MeasureSpec.getMode(spec) == MeasureSpec.UNSPECIFIED ? 0 : MeasureSpec.getSize(spec);
    }

    @Override
    protected void onLayout(boolean changed, int left, int top, int right, int bottom) {
        for (int i = 0; i < getChildCount(); i++) {
            View child = getChildAt(i);
            ViewGroup.LayoutParams raw = child.getLayoutParams();
            if (!(raw instanceof Params)) {
                continue;
            }
            Params params = (Params) raw;
            int width = Math.max(0, params.width);
            int height = Math.max(0, params.height);
            // A child placed while a layout pass was running (Rust answers a
            // size change synchronously) missed that pass's measure: its
            // text would keep the layout of its old width.
            if (child.getMeasuredWidth() != width || child.getMeasuredHeight() != height) {
                child.measure(MeasureSpec.makeMeasureSpec(width, MeasureSpec.EXACTLY),
                    MeasureSpec.makeMeasureSpec(height, MeasureSpec.EXACTLY));
            }
            child.layout(params.x, params.y, params.x + width, params.y + height);
        }
    }

    @Override
    protected void onSizeChanged(int width, int height, int oldWidth, int oldHeight) {
        super.onSizeChanged(width, height, oldWidth, oldHeight);
        if (root) {
            RnBridge.nativeResized(window, width, height);
        }
    }

    @Override
    public boolean dispatchTouchEvent(MotionEvent event) {
        if (root && RnPointer.offer(window, event)) {
            return true;
        }
        return super.dispatchTouchEvent(event);
    }

    @Override
    public boolean dispatchGenericMotionEvent(MotionEvent event) {
        if (root && RnPointer.offer(window, event)) {
            return true;
        }
        return super.dispatchGenericMotionEvent(event);
    }

    /**
     * Tab moves in the order of the tree, as on every other backend: down
     * one column and then the next. Android's own search sorts the children
     * of each container by position, and would go across those of a grid.
     */
    @Override
    public View focusSearch(View focused, int direction) {
        if (root && (direction == FOCUS_FORWARD || direction == FOCUS_BACKWARD)) {
            List<View> stops = new ArrayList<>();
            addStops(this, focused, stops);
            int count = stops.size();
            int at = focused == null ? -1 : stops.indexOf(focused);
            boolean forward = direction == FOCUS_FORWARD;
            int next = forward ? at + 1 : at < 0 ? count - 1 : at - 1;
            if (count > 0 && (focused == null || at >= 0)) {
                if (next >= 0 && next < count) {
                    return stops.get(next);
                }
                if (getContext() instanceof RnActivity) {
                    return stops.get(forward ? 0 : count - 1);
                }
                // In a host's screen, past the end is the host's next view.
            }
        }
        return super.focusSearch(focused, direction);
    }

    /**
     * What is typed in, and what a screen reader asks for, is scrolled to by
     * every scroll view around it, but by none further than its content is
     * long, and a row of a virtual list may be held past that. Android asks
     * from the inside out and goes on from where each view was at the start,
     * so Rust hears of it when all have been asked, at the root, and scrolls
     * to what asked ({@code WindowRegistry::reveal}) before a frame is drawn.
     */
    @Override
    public boolean requestChildRectangleOnScreen(View child, Rect rect, boolean immediate) {
        RnViews.Tag tag = RnViews.tagOf(child);
        if (tag != null) {
            for (ViewParent at = getParent(); at != null; at = at.getParent()) {
                if (at instanceof RnLayout && ((RnLayout) at).root) {
                    // The first is what asked: the others are around it.
                    if (((RnLayout) at).asked == null) {
                        ((RnLayout) at).asked = tag;
                    }
                    break;
                }
            }
        }
        boolean scrolled = super.requestChildRectangleOnScreen(child, rect, immediate);
        RnViews.Tag shown = asked;
        asked = null;
        if (shown != null) {
            RnViews.report(shown, Rn.EV_REVEAL, 0, 0, null);
        }
        return scrolled;
    }

    /** Whether Tab passes {@code view} by, for its node takes no focus. */
    private static boolean isPassed(View view, View focused) {
        return view != focused && !(view instanceof ViewGroup) && !RnAccess.isStop(view);
    }

    /** What a host's screen asks for as Tab goes on from here, or comes here. */
    @Override
    public void addFocusables(ArrayList<View> views, int direction, int mode) {
        int from = views.size();
        super.addFocusables(views, direction, mode);
        if (root && (direction == FOCUS_FORWARD || direction == FOCUS_BACKWARD)) {
            View focused = findFocus();
            for (int i = views.size() - 1; i >= from; i--) {
                if (isPassed(views.get(i), focused)) {
                    views.remove(i);
                }
            }
        }
    }

    /**
     * Adds what Tab stops at, at or under {@code view}, in tree order. What
     * has the focus is one, to go on from, though its node takes none: a row
     * that is no longer its list's current one, say.
     */
    private static void addStops(View view, View focused, List<View> stops) {
        if (view.getVisibility() != VISIBLE) {
            return;
        }
        if (view instanceof RnTabs) {
            View tab = ((RnTabs) view).stop();
            if (tab != null) {
                addStops(tab, focused, stops);
            }
            return;
        }
        boolean stop = view.isFocusable() && view.isEnabled() && view.getWidth() > 0
            && view.getHeight() > 0;
        int descendants = view instanceof ViewGroup
            ? ((ViewGroup) view).getDescendantFocusability() : FOCUS_BLOCK_DESCENDANTS;
        stop &= !isPassed(view, focused);
        if (stop && descendants != FOCUS_AFTER_DESCENDANTS) {
            stops.add(view);
        }
        if (descendants == FOCUS_BLOCK_DESCENDANTS) {
            return;
        }
        int before = stops.size();
        ViewGroup group = (ViewGroup) view;
        for (int i = 0; i < group.getChildCount(); i++) {
            addStops(group.getChildAt(i), focused, stops);
        }
        if (stop && descendants == FOCUS_AFTER_DESCENDANTS && stops.size() == before) {
            stops.add(view);
        }
    }

    @Override
    protected ViewGroup.LayoutParams generateDefaultLayoutParams() {
        return new Params();
    }

    @Override
    protected boolean checkLayoutParams(ViewGroup.LayoutParams params) {
        return params instanceof Params;
    }

    @Override
    public boolean shouldDelayChildPressedState() {
        return false;
    }

    @Override
    public boolean dispatchHoverEvent(android.view.MotionEvent event) {
        // A screen reader exploring by touch reaches virtual elements here.
        return RnAccess.dispatchHover(this, event) || super.dispatchHoverEvent(event);
    }

    @Override
    public boolean onTouchEvent(MotionEvent event) {
        return RnInput.touched(this, event) || super.onTouchEvent(event);
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent event) {
        return RnInput.centred(this, code, event) || super.onKeyDown(code, event);
    }

    @Override
    public boolean onKeyUp(int code, KeyEvent event) {
        return RnInput.centred(this, code, event) || super.onKeyUp(code, event);
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused) {
            RnInput.askAgain(this);
        }
    }

    @Override
    protected void onWindowVisibilityChanged(int visibility) {
        super.onWindowVisibilityChanged(visibility);
        if (visibility != VISIBLE) {
            RnInput.giveUp(this);
        }
    }

    @Override
    public boolean onCheckIsTextEditor() {
        // A focused framework view is a custom text target (`RnInput`).
        return isFocused() && RnViews.tagOf(this) != null;
    }

    @Override
    public android.view.inputmethod.InputConnection onCreateInputConnection(
        android.view.inputmethod.EditorInfo info) {
        return RnInput.connect(this, info);
    }
}
