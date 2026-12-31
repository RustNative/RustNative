package dev.rustnative.android;

import android.content.Context;
import android.graphics.Rect;
import android.os.Build;
import android.os.Bundle;
import android.text.SpannableStringBuilder;
import android.text.Spanned;
import android.text.style.ClickableSpan;
import android.view.MotionEvent;
import android.view.View;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityManager;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityNodeProvider;
import android.widget.EditText;
import android.widget.TextView;
import java.util.ArrayList;
import java.util.List;

/**
 * The portable accessibility model on {@link AccessibilityNodeInfo}
 * ({@code accessibility.rs}): one {@link Delegate} per view carries what
 * the model says about it — role (as the class name services read, or a
 * role description), name, description, value, states, position in a set,
 * relations, automation id — and turns the actions a screen reader performs
 * into portable actions. A view whose node declares virtual elements (a
 * canvas's drawn regions) gets a {@link Provider} exposing them as virtual
 * views.
 */
final class RnAccess {
    private RnAccess() {}

    // Flags (`accessibility.rs`'s `flags`).
    static final int CHECKABLE = 1;
    static final int CHECKED = 2;
    static final int MIXED = 4;
    static final int EXPANDABLE = 8;
    static final int EXPANDED = 16;
    static final int SELECTED = 32;
    static final int BUSY = 64;
    static final int READ_ONLY = 128;
    static final int REQUIRED = 256;
    static final int HEADING = 512;
    static final int INVOKE = 1024;
    static final int RANGE = 2048;
    static final int SELECTABLE = 4096;
    static final int HIDDEN = 8192;
    static final int FOCUSABLE = 16384;
    static final int TEXT_VALUE = 32768;

    // Portable actions, as reported (`EV_ACCESSIBILITY`'s `a`).
    static final int ACT_INVOKE = 1;
    static final int ACT_INCREMENT = 2;
    static final int ACT_DECREMENT = 3;
    static final int ACT_EXPAND = 4;
    static final int ACT_COLLAPSE = 5;
    static final int ACT_TOGGLE = 6;
    static final int ACT_SELECT = 7;
    static final int ACT_SET_VALUE = 8;
    static final int ACT_SET_RANGE = 9;
    static final int ACT_SCROLL_INTO_VIEW = 10;
    static final int ACT_FOCUS = 11;

    /** The extra TalkBack reads a role description from. */
    static final String ROLE_DESCRIPTION = "AccessibilityNodeInfo.roleDescription";

    /** Android's version; the suite tries an older one's ways. */
    static int sdk = Build.VERSION.SDK_INT;

    /**
     * Gives {@code info} the text it tells of the field {@code host} once
     * more, as a copy. A node keeps the text it is given beside the one it
     * tells, and before Android 9 also once it is put away to be used again:
     * there that is the field's own text, with the field, and what is typed
     * in a masked one. A service is told the same.
     */
    static void letGo(View host, AccessibilityNodeInfo info) {
        if (sdk >= 28 || !(host instanceof EditText)) {
            return;
        }
        CharSequence told = info.getText();
        if (told instanceof Spanned) {
            if (((Spanned) told).getSpans(0, told.length(), ClickableSpan.class).length > 0) {
                // A link that a service presses is looked for in the text given first.
                return;
            }
            // Unlike the node's own copy, this one leaves the field's watchers out.
            told = new SpannableStringBuilder(told);
        }
        info.setText(told);
    }

    /** What the model says about one view (or one virtual element). */
    static final class Spec {
        String className;
        String role;
        String name;
        String description;
        String state;
        String id;
        int flags;
        int index = -1;
        int size;
        float min;
        float max;
        float current;
        View labeledBy;
        Rect bounds = new Rect();
        /** A virtual element's id, and that of the one it is in (-1: the view). */
        int virtual;
        int parent;

        void apply(View host, AccessibilityNodeInfo info) {
            if (className != null) {
                info.setClassName(className);
            }
            if (role != null) {
                info.getExtras().putCharSequence(ROLE_DESCRIPTION, role);
            }
            if (name != null) {
                boolean shown = host instanceof TextView
                    && name.equals(String.valueOf(((TextView) host).getText()));
                if (!shown) {
                    info.setContentDescription(name);
                }
            }
            if (description != null) {
                if (Build.VERSION.SDK_INT >= 26) {
                    info.setHintText(description);
                } else {
                    info.setTooltipText(description);
                }
            }
            if (state != null) {
                if (sdk >= 30) {
                    info.setStateDescription(state);
                } else {
                    // Of a field, what the node tells and not what the view
                    // holds: a masked one's own text is in no description,
                    // whatever is asked below. What a button's node tells may
                    // be in capitals, as it is drawn.
                    CharSequence said = name != null ? name
                        : host instanceof EditText ? info.getText()
                        : host instanceof TextView ? ((TextView) host).getText() : null;
                    if (info.isEditable() || said == null || said.length() == 0) {
                        // A description would be read in place of what is
                        // typed, or of what a container has in it.
                        info.setHintText(with(description, state));
                    } else {
                        info.setContentDescription(with(said, state));
                    }
                }
            }
            if ((flags & CHECKABLE) != 0) {
                info.setCheckable(true);
                info.setChecked((flags & CHECKED) != 0);
            }
            if ((flags & SELECTABLE) != 0) {
                info.setSelected((flags & SELECTED) != 0);
                // A screen reader's double tap is a click.
                info.setClickable(true);
                info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK);
                // Android offers to select and to clear on every view, whatever it is.
                info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_CLEAR_SELECTION);
                if ((flags & SELECTED) == 0) {
                    info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SELECT);
                } else {
                    info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SELECT);
                }
            }
            if ((flags & HEADING) != 0 && Build.VERSION.SDK_INT >= 28) {
                info.setHeading(true);
            }
            if ((flags & READ_ONLY) != 0) {
                info.setEditable(false);
                info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SET_TEXT);
                info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SET_PROGRESS);
                if (RnReadOnly.changes(host, AccessibilityNodeInfo.ACTION_CLICK)) {
                    RnReadOnly.notClicked(info);
                    // Selecting a widget is a click on it.
                    info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SELECT);
                }
                if (RnReadOnly.changes(host, AccessibilityNodeInfo.ACTION_SCROLL_FORWARD)) {
                    info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_FORWARD);
                    info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_BACKWARD);
                }
            }
            if ((flags & RANGE) != 0) {
                info.setRangeInfo(AccessibilityNodeInfo.RangeInfo.obtain(
                    AccessibilityNodeInfo.RangeInfo.RANGE_TYPE_FLOAT, min, max, current));
                if ((flags & READ_ONLY) == 0) {
                    info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SET_PROGRESS);
                    info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_FORWARD);
                    info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_BACKWARD);
                }
            }
            if ((flags & EXPANDABLE) != 0) {
                info.addAction((flags & EXPANDED) != 0
                    ? AccessibilityNodeInfo.AccessibilityAction.ACTION_COLLAPSE
                    : AccessibilityNodeInfo.AccessibilityAction.ACTION_EXPAND);
            }
            if ((flags & INVOKE) != 0 && ((flags & READ_ONLY) == 0
                || !RnReadOnly.changes(host, AccessibilityNodeInfo.ACTION_CLICK))) {
                info.setClickable(true);
                info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK);
            }
            if ((flags & FOCUSABLE) != 0) {
                info.setFocusable(true);
            }
            if ((flags & TEXT_VALUE) != 0 && (flags & READ_ONLY) == 0) {
                info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SET_TEXT);
            }
            if (index >= 0) {
                info.setCollectionItemInfo(AccessibilityNodeInfo.CollectionItemInfo.obtain(
                    index, 1, 0, 1, (flags & HEADING) != 0, (flags & SELECTED) != 0));
            }
            if (labeledBy != null) {
                info.setLabeledBy(labeledBy);
            }
            if (id != null) {
                info.setViewIdResourceName(id);
            }
        }

        /** What is said of an element, and its state after it. */
        private static CharSequence with(CharSequence said, String state) {
            return said == null || said.length() == 0 ? state : said + ", " + state;
        }

        /** Whether the Android action {@code code} would change a node's value. */
        boolean changes(int code) {
            return code == AccessibilityNodeInfo.ACTION_SET_TEXT
                || code == AccessibilityNodeInfo.ACTION_PASTE
                || code == AccessibilityNodeInfo.ACTION_CUT
                || code == android.R.id.accessibilityActionSetProgress
                || ((flags & RANGE) != 0 && (code == AccessibilityNodeInfo.ACTION_SCROLL_FORWARD
                    || code == AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD));
        }

        /** The portable action an Android action stands for, or 0. */
        int action(int code, Bundle arguments) {
            if ((flags & READ_ONLY) != 0 && changes(code)) {
                return 0;
            }
            if (code == AccessibilityNodeInfo.ACTION_CLICK && (flags & INVOKE) != 0) {
                return (flags & CHECKABLE) != 0 ? ACT_TOGGLE : ACT_INVOKE;
            }
            if (code == AccessibilityNodeInfo.ACTION_EXPAND && (flags & EXPANDABLE) != 0) {
                return ACT_EXPAND;
            }
            if (code == AccessibilityNodeInfo.ACTION_COLLAPSE && (flags & EXPANDABLE) != 0) {
                return ACT_COLLAPSE;
            }
            if ((flags & RANGE) != 0) {
                if (code == AccessibilityNodeInfo.ACTION_SCROLL_FORWARD) {
                    return ACT_INCREMENT;
                }
                if (code == AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD) {
                    return ACT_DECREMENT;
                }
                if (code == android.R.id.accessibilityActionSetProgress) {
                    return ACT_SET_RANGE;
                }
            }
            if (code == AccessibilityNodeInfo.ACTION_SET_TEXT && (flags & TEXT_VALUE) != 0) {
                return ACT_SET_VALUE;
            }
            if ((code == AccessibilityNodeInfo.ACTION_SELECT || code == AccessibilityNodeInfo.ACTION_CLICK)
                && (flags & SELECTABLE) != 0) {
                return ACT_SELECT;
            }
            return 0;
        }
    }

    /** Carries one view's spec, and its virtual elements' provider. */
    static final class Delegate extends View.AccessibilityDelegate {
        final long window;
        final int tag;
        final Spec spec = new Spec();
        Provider provider;

        Delegate(long window, int tag) {
            this.window = window;
            this.tag = tag;
        }

        @Override
        public void onInitializeAccessibilityNodeInfo(View host, AccessibilityNodeInfo info) {
            super.onInitializeAccessibilityNodeInfo(host, info);
            spec.apply(host, info);
            letGo(host, info);
        }

        @Override
        public boolean performAccessibilityAction(View host, int action, Bundle arguments) {
            // A platform widget's own action is its own: the widget acts,
            // and its listener reports what changed, as for a tap or drag.
            // The framework's containers and canvases have no actions of
            // their own; theirs are the portable ones.
            boolean framework = host instanceof RnLayout || host instanceof RnCanvasView;
            if (!framework && action == AccessibilityNodeInfo.ACTION_SELECT
                && (spec.flags & SELECTABLE) != 0) {
                // Android would draw it as selected, and tell nobody. A
                // widget is chosen with a click.
                action = AccessibilityNodeInfo.ACTION_CLICK;
            }
            if ((spec.flags & READ_ONLY) != 0
                && (spec.changes(action) || RnReadOnly.changes(host, action))) {
                return false;
            }
            if (!framework && super.performAccessibilityAction(host, action, arguments)) {
                return true;
            }
            int portable = spec.action(action, arguments);
            if (portable != 0) {
                report(window, tag, portable, -1, value(action, arguments));
                return true;
            }
            return framework && super.performAccessibilityAction(host, action, arguments);
        }

        @Override
        public AccessibilityNodeProvider getAccessibilityNodeProvider(View host) {
            return provider;
        }
    }

    static String value(int action, Bundle arguments) {
        if (arguments == null) {
            return null;
        }
        if (action == android.R.id.accessibilityActionSetProgress) {
            return Float.toString(arguments.getFloat(
                AccessibilityNodeInfo.ACTION_ARGUMENT_PROGRESS_VALUE));
        }
        if (action == AccessibilityNodeInfo.ACTION_SET_TEXT) {
            CharSequence text = arguments.getCharSequence(
                AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE);
            return text == null ? "" : text.toString();
        }
        return null;
    }

    static void report(long window, int tag, int action, int element, String value) {
        RnBridge.nativeViewEvent(window, tag, Rn.EV_ACCESSIBILITY, action, element, value);
    }

    /** Empty strings stand for "not said" across the arrays Rust sends. */
    static String said(String text) {
        return text == null || text.isEmpty() ? null : text;
    }

    /**
     * Whether the node of {@code view} takes the focus, so that Tab stops
     * there. Android's own view does in any case: a component can still give
     * it the focus, and a finger and a screen reader press it.
     */
    static boolean isStop(View view) {
        RnViews.Tag held = RnViews.tagOf(view);
        return held == null || held.access == null
            || (held.access.spec.flags & FOCUSABLE) != 0;
    }

    static Delegate delegate(View view, long window, int tag) {
        // Kept in the view's tag: a view tells its delegate only from API 29.
        RnViews.Tag held = RnViews.tagOf(view);
        if (held.access == null) {
            held.access = new Delegate(window, tag);
            view.setAccessibilityDelegate(held.access);
        }
        return held.access;
    }

    /**
     * Takes off {@code view} all the model said of it, for another node to
     * have it. False, and nothing done, while a service may hold on to it:
     * it reads the view now, or knows elements of it by their numbers.
     */
    static boolean clear(View view) {
        RnViews.Tag held = RnViews.tagOf(view);
        if (view.isAccessibilityFocused() || (held.access != null && held.access.provider != null)) {
            return false;
        }
        held.access = null;
        view.setAccessibilityDelegate(null);
        view.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_AUTO);
        if (Build.VERSION.SDK_INT >= 28) {
            view.setAccessibilityPaneTitle(null);
        }
        return true;
    }

    /**
     * Applies a node's model to its view. {@code strings}: class name, role
     * description, name, description, state, automation id, pane title.
     * {@code ints}: flags, index in set, set size. {@code floats}: min, max,
     * current.
     */
    static void apply(View view, long window, int tag, String[] strings, int[] ints,
        float[] floats) {
        Delegate delegate = delegate(view, window, tag);
        Spec spec = delegate.spec;
        spec.className = said(strings[0]);
        spec.role = said(strings[1]);
        spec.name = said(strings[2]);
        spec.description = said(strings[3]);
        spec.state = said(strings[4]);
        spec.id = said(strings[5]);
        spec.flags = ints[0];
        spec.index = ints[1];
        spec.size = ints[2];
        spec.min = floats[0];
        spec.max = floats[1];
        spec.current = floats[2];
        int importance = (spec.flags & HIDDEN) != 0
            ? View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
            : View.IMPORTANT_FOR_ACCESSIBILITY_AUTO;
        if ((spec.flags & HIDDEN) == 0 && (spec.className != null || spec.name != null
            || (spec.flags & (INVOKE | RANGE | CHECKABLE | HEADING)) != 0)) {
            importance = View.IMPORTANT_FOR_ACCESSIBILITY_YES;
        }
        if (view.getImportantForAccessibility() != importance) {
            view.setImportantForAccessibility(importance);
        }
        if (Build.VERSION.SDK_INT >= 28) {
            String pane = said(strings[6]);
            CharSequence current = view.getAccessibilityPaneTitle();
            if (pane == null ? current != null : !pane.contentEquals(current == null ? "" : current)) {
                view.setAccessibilityPaneTitle(pane);
            }
        }
        if (view.getParent() != null) {
            view.getParent().notifySubtreeAccessibilityStateChanged(view, view,
                AccessibilityEvent.CONTENT_CHANGE_TYPE_UNDEFINED);
        }
    }

    /** Sets which view labels {@code view} (null: none). */
    static void setLabeledBy(View view, long window, int tag, View label) {
        delegate(view, window, tag).spec.labeledBy = label;
    }

    /**
     * Announces what a live region says now; {@code interrupt} first cuts
     * short what the service is saying.
     */
    @SuppressWarnings("deprecation")
    static void announce(View view, String text, boolean interrupt) {
        AccessibilityManager manager = (AccessibilityManager) view.getContext()
            .getSystemService(Context.ACCESSIBILITY_SERVICE);
        if (manager == null || !manager.isEnabled()) {
            return;
        }
        if (interrupt) {
            manager.interrupt();
        }
        view.announceForAccessibility(text);
    }

    /**
     * Sets the virtual elements of {@code view}: per element, its strings
     * (class name, role, name, description, state, id), ints (flags, index,
     * size, its id, the id of the element it is in or -1), bounds (left, top, right, bottom in the view's pixels), and
     * floats (min, max, current).
     */
    static void setElements(View view, long window, int tag, String[] strings, int[] ints,
        int[] bounds, float[] floats) {
        Delegate delegate = delegate(view, window, tag);
        int count = ints.length / 5;
        if (count == 0) {
            delegate.provider = null;
            return;
        }
        if (delegate.provider == null) {
            delegate.provider = new Provider(view, delegate);
        }
        List<Spec> elements = new ArrayList<>();
        for (int i = 0; i < count; i++) {
            Spec spec = new Spec();
            spec.className = said(strings[i * 6]);
            spec.role = said(strings[i * 6 + 1]);
            spec.name = said(strings[i * 6 + 2]);
            spec.description = said(strings[i * 6 + 3]);
            spec.state = said(strings[i * 6 + 4]);
            spec.id = said(strings[i * 6 + 5]);
            spec.flags = ints[i * 5];
            spec.index = ints[i * 5 + 1];
            spec.size = ints[i * 5 + 2];
            spec.virtual = ints[i * 5 + 3];
            spec.parent = ints[i * 5 + 4];
            spec.bounds = new Rect(bounds[i * 4], bounds[i * 4 + 1], bounds[i * 4 + 2],
                bounds[i * 4 + 3]);
            spec.min = floats[i * 3];
            spec.max = floats[i * 3 + 1];
            spec.current = floats[i * 3 + 2];
            elements.add(spec);
        }
        delegate.provider.elements = elements;
        if (view.getParent() != null) {
            // The platform sends these at most every 100 ms, however often
            // an animated canvas changes.
            view.getParent().notifySubtreeAccessibilityStateChanged(view, view,
                AccessibilityEvent.CONTENT_CHANGE_TYPE_SUBTREE);
        }
    }

    /** Exposes a view's virtual elements as virtual views. */
    static final class Provider extends AccessibilityNodeProvider {
        final View host;
        final Delegate delegate;
        List<Spec> elements = new ArrayList<>();
        int focused = Integer.MIN_VALUE;
        int hovered = Integer.MIN_VALUE;

        Provider(View host, Delegate delegate) {
            this.host = host;
            this.delegate = delegate;
        }

        /** The element with id {@code virtualId}, or null: it is gone. */
        Spec element(int virtualId) {
            for (Spec spec : elements) {
                if (spec.virtual == virtualId) {
                    return spec;
                }
            }
            return null;
        }

        private void addChildren(AccessibilityNodeInfo info, int parent) {
            for (Spec spec : elements) {
                if (spec.parent == parent) {
                    info.addChild(host, spec.virtual);
                }
            }
        }

        @Override
        public AccessibilityNodeInfo createAccessibilityNodeInfo(int virtualId) {
            if (virtualId == View.NO_ID) {
                AccessibilityNodeInfo info = AccessibilityNodeInfo.obtain(host);
                host.onInitializeAccessibilityNodeInfo(info);
                addChildren(info, -1);
                return info;
            }
            Spec spec = element(virtualId);
            if (spec == null) {
                return null;
            }
            AccessibilityNodeInfo info = AccessibilityNodeInfo.obtain(host, virtualId);
            if (spec.parent < 0) {
                info.setParent(host);
            } else {
                info.setParent(host, spec.parent);
            }
            addChildren(info, virtualId);
            info.setPackageName(host.getContext().getPackageName());
            info.setClassName(spec.className != null ? spec.className : "android.view.View");
            info.setBoundsInParent(spec.bounds);
            int[] location = new int[2];
            host.getLocationOnScreen(location);
            Rect screen = new Rect(spec.bounds);
            screen.offset(location[0], location[1]);
            info.setBoundsInScreen(screen);
            info.setVisibleToUser(host.isShown());
            info.setEnabled(host.isEnabled());
            info.setFocusable(true);
            info.setAccessibilityFocused(focused == virtualId);
            info.addAction(focused == virtualId
                ? AccessibilityNodeInfo.AccessibilityAction.ACTION_CLEAR_ACCESSIBILITY_FOCUS
                : AccessibilityNodeInfo.AccessibilityAction.ACTION_ACCESSIBILITY_FOCUS);
            spec.apply(host, info);
            if (spec.name != null) {
                info.setContentDescription(spec.name);
            }
            return info;
        }

        @Override
        public boolean performAction(int virtualId, int action, Bundle arguments) {
            if (virtualId == View.NO_ID) {
                return host.performAccessibilityAction(action, arguments);
            }
            Spec spec = element(virtualId);
            if (spec == null) {
                return false;
            }
            if (action == AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS) {
                if (focused != virtualId) {
                    int previous = focused;
                    focused = virtualId;
                    send(previous, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUS_CLEARED);
                    send(virtualId, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUSED);
                }
                return true;
            }
            if (action == AccessibilityNodeInfo.ACTION_CLEAR_ACCESSIBILITY_FOCUS) {
                if (focused == virtualId) {
                    focused = Integer.MIN_VALUE;
                    send(virtualId, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUS_CLEARED);
                }
                return true;
            }
            int portable = spec.action(action, arguments);
            if (portable == 0 && action == AccessibilityNodeInfo.ACTION_CLICK) {
                portable = ACT_INVOKE;
            }
            if (portable != 0) {
                report(delegate.window, delegate.tag, portable, virtualId, value(action, arguments));
                return true;
            }
            return false;
        }

        void send(int virtualId, int type) {
            if (virtualId < 0 || host.getParent() == null) {
                return;
            }
            AccessibilityEvent event = AccessibilityEvent.obtain(type);
            event.setPackageName(host.getContext().getPackageName());
            event.setSource(host, virtualId);
            host.getParent().requestSendAccessibilityEvent(host, event);
        }

        /** Explore-by-touch: the element under a hovering finger. */
        boolean hover(MotionEvent event) {
            AccessibilityManager manager = (AccessibilityManager)
                host.getContext().getSystemService(android.content.Context.ACCESSIBILITY_SERVICE);
            if (manager == null || !manager.isTouchExplorationEnabled()) {
                return false;
            }
            int found = Integer.MIN_VALUE;
            for (int i = elements.size() - 1; i >= 0; i--) {
                if (elements.get(i).bounds.contains((int) event.getX(), (int) event.getY())) {
                    found = elements.get(i).virtual;
                    break;
                }
            }
            if (event.getAction() == MotionEvent.ACTION_HOVER_EXIT) {
                found = Integer.MIN_VALUE;
            }
            if (found != hovered) {
                send(found, AccessibilityEvent.TYPE_VIEW_HOVER_ENTER);
                send(hovered, AccessibilityEvent.TYPE_VIEW_HOVER_EXIT);
                hovered = found;
            }
            return found != Integer.MIN_VALUE;
        }
    }

    /** Routes a hover to the view's virtual elements; whether one took it. */
    static boolean dispatchHover(View view, MotionEvent event) {
        RnViews.Tag held = RnViews.tagOf(view);
        return held != null && held.access != null && held.access.provider != null
            && held.access.provider.hover(event);
    }
}
