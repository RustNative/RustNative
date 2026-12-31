package dev.rustnative.android;

import android.content.Context;
import android.content.res.ColorStateList;
import android.graphics.Typeface;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.accessibility.AccessibilityNodeInfo;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.util.ArrayList;

/**
 * A tab bar: a row of tabs, one selected, each reported as a tab to
 * accessibility services. Content switching is the framework's (every tab's
 * content stays mounted and hidden unless selected), so this view only
 * shows and reports the selection.
 *
 * <p>A tab takes the focus, and the bar is the node that is told of it. Tab
 * stops here once, at {@link #stop}; the arrow keys go along the tabs.
 */
final class RnTabs extends LinearLayout {
    private final RnViews.Tag tag;
    private int selected = -1;
    /** Whether the focus goes from one tab to another. */
    private boolean within;

    RnTabs(Context context, RnViews.Tag tag) {
        super(context);
        this.tag = tag;
        setOrientation(HORIZONTAL);
    }

    /**
     * Shows {@code labels}. The tabs that are there stay, with the focus and
     * a screen reader's place in them.
     */
    void set(String[] labels, int selected) {
        View focused = getFocusedChild();
        if (focused != null && labels.length > 0 && indexOfChild(focused) >= labels.length) {
            // Before its tab goes: Android would give it to another control.
            getChildAt(Math.max(0, Math.min(selected, labels.length - 1))).requestFocus();
        }
        while (getChildCount() > labels.length) {
            removeViewAt(getChildCount() - 1);
        }
        for (int i = 0; i < labels.length; i++) {
            TextView tab = (TextView) getChildAt(i);
            if (tab == null) {
                tab = tab(labels[i], i);
                RnViews.enable(tab, isEnabled());
                addView(tab, new LayoutParams(0, LayoutParams.MATCH_PARENT, 1f));
            } else if (!labels[i].equals(tab.getText().toString())) {
                tab.setText(labels[i]);
            }
        }
        this.selected = selected;
        for (int i = 0; i < getChildCount(); i++) {
            TextView tab = (TextView) getChildAt(i);
            boolean on = i == selected;
            tab.setSelected(on);
            tab.setTypeface(null, on ? Typeface.BOLD : Typeface.NORMAL);
        }
    }

    /** Where Tab stops: the tab with the focus, else the selected one. */
    View stop() {
        View focused = getFocusedChild();
        View chosen = focused != null ? focused : getChildAt(selected);
        return chosen != null ? chosen : getChildAt(0);
    }

    @Override
    public void addFocusables(ArrayList<View> views, int direction, int mode) {
        if (direction == FOCUS_FORWARD || direction == FOCUS_BACKWARD) {
            View stop = stop();
            if (stop != null) {
                stop.addFocusables(views, direction, mode);
            }
        } else {
            super.addFocusables(views, direction, mode);
        }
    }

    @Override
    public void requestChildFocus(View child, View focused) {
        within = getFocusedChild() != null;
        super.requestChildFocus(child, focused);
        within = false;
    }

    private TextView tab(String label, final int index) {
        TextView tab = new TextView(getContext()) {
            @Override
            public void onInitializeAccessibilityNodeInfo(AccessibilityNodeInfo info) {
                super.onInitializeAccessibilityNodeInfo(info);
                info.setClassName("android.widget.TabWidget$Tab");
                info.setSelected(index == selected);
                info.setCollectionItemInfo(AccessibilityNodeInfo.CollectionItemInfo.obtain(0, 1,
                    index, 1, false, index == selected));
            }
        };
        tab.setText(label);
        tab.setGravity(Gravity.CENTER);
        tab.setClickable(true);
        tab.setFocusable(true);
        TypedValue padding = new TypedValue();
        int pixels = (int) TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, 12,
            getResources().getDisplayMetrics());
        tab.setPadding(pixels, pixels, pixels, pixels);
        TypedValue background = new TypedValue();
        if (getContext().getTheme().resolveAttribute(android.R.attr.selectableItemBackground,
            background, true)) {
            tab.setBackgroundResource(background.resourceId);
        }
        TypedValue accent = new TypedValue();
        if (getContext().getTheme().resolveAttribute(android.R.attr.colorAccent, accent, true)) {
            int normal = tab.getCurrentTextColor();
            tab.setTextColor(new ColorStateList(
                new int[][] {new int[] {android.R.attr.state_selected}, new int[0]},
                new int[] {accent.data, normal}));
        }
        tab.setOnFocusChangeListener(new View.OnFocusChangeListener() {
            @Override
            public void onFocusChange(View v, boolean focused) {
                if (!within) {
                    RnViews.report(tag, focused ? Rn.EV_FOCUS : Rn.EV_BLUR, 0, 0, null);
                }
            }
        });
        tab.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                RnViews.report(tag, Rn.EV_TAB, index, 0, null);
            }
        });
        return tab;
    }

    @Override
    public void onInitializeAccessibilityNodeInfo(AccessibilityNodeInfo info) {
        super.onInitializeAccessibilityNodeInfo(info);
        info.setClassName("android.widget.TabWidget");
        info.setCollectionInfo(AccessibilityNodeInfo.CollectionInfo.obtain(1, getChildCount(),
            false, AccessibilityNodeInfo.CollectionInfo.SELECTION_MODE_SINGLE));
    }
}
