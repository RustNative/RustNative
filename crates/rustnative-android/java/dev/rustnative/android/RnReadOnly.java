package dev.rustnative.android;

import android.content.Context;
import android.text.Editable;
import android.text.InputFilter;
import android.text.Spanned;
import android.view.MotionEvent;
import android.view.View;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.InputMethodManager;
import android.widget.CompoundButton;
import android.widget.EditText;
import android.widget.ListView;
import android.widget.SeekBar;
import android.widget.Spinner;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * Controls whose value is only read ({@code AccessibilityInfo::read_only}).
 * One takes the focus, and only a render changes it.
 *
 * <p>A field's text can be selected and copied. No keyboard is shown for
 * it, and what still reaches its text, through the connection of a keyboard
 * that was there before or as a paste, is turned away by {@link Hold}.
 *
 * <p>A select and a date open nothing to choose from, and take no choice
 * from what was open before. Any other control says what it was changed to
 * only once it was, whoever did it and however: its listener ({@link RnViews})
 * puts back what Rust last set, before a frame shows anything else, and
 * reports nothing.
 */
final class RnReadOnly {
    private RnReadOnly() {}

    /** Keeps what a field holds as it is. {@code setText} is a render's. */
    private static final class Hold implements InputFilter {
        private final EditText edit;

        Hold(EditText edit) {
            this.edit = edit;
        }

        @Override
        public CharSequence filter(CharSequence source, int start, int end, Spanned dest,
            int destStart, int destEnd) {
            // `setText` filters what it is given against nothing.
            return dest == edit.getText() ? dest.subSequence(destStart, destEnd) : null;
        }
    }

    /** The field a person types in at {@code view}, or null. */
    private static EditText field(View view) {
        return view instanceof RnStepper ? ((RnStepper) view).number()
            : view instanceof EditText ? (EditText) view : null;
    }

    /** Whether the node of {@code tag} is only read now. */
    static boolean is(RnViews.Tag tag) {
        return tag != null && tag.readOnly;
    }

    /** Whether the accessibility action {@code code} changes {@code view}, or opens it to be. */
    static boolean changes(View view, int code) {
        if (view instanceof SeekBar) {
            return code == AccessibilityNodeInfo.ACTION_SCROLL_FORWARD
                || code == AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD;
        }
        RnViews.Tag tag = RnViews.tagOf(view);
        return code == AccessibilityNodeInfo.ACTION_CLICK && (view instanceof CompoundButton
            || (tag != null && (tag.kind == Rn.SELECT || tag.kind == Rn.DATE)));
    }

    /** Whether {@code button}, just set to {@code checked}, stays as it was, being only read. */
    static boolean kept(RnViews.Tag tag, CompoundButton button, boolean checked) {
        if (is(tag) && checked != tag.checked) {
            button.setChecked(tag.checked);
        }
        return is(tag);
    }

    /** A select, whose list does not open while it is only read. */
    static final class Choice extends Spinner {
        Choice(Context context) {
            super(context, Spinner.MODE_DROPDOWN);
        }

        @Override
        public boolean performClick() {
            return is(RnViews.tagOf(this)) || super.performClick();
        }

        // A finger that goes down on it and moves opens the list as well.
        @Override
        public boolean onTouchEvent(MotionEvent event) {
            return !is(RnViews.tagOf(this)) && super.onTouchEvent(event);
        }

        // What Android's own list, dialog and autofill choose with; a render
        // does with the other one. The list may have been open before. A
        // listener would hear of every item it comes to stand at, also of
        // the first one while nothing is selected.
        @Override
        public void setSelection(int position) {
            RnViews.Tag tag = RnViews.tagOf(this);
            if (is(tag)) {
                return;
            }
            super.setSelection(position);
            if (tag != null && position != tag.selected) {
                RnViews.select(tag, this, position);
                RnViews.report(tag, Rn.EV_SELECTION, position, 0, null);
            }
        }
    }

    /** A list box, whose rows offer a screen reader no click while it is only read. */
    static final class Items extends ListView {
        Items(Context context) {
            super(context);
        }

        @Override
        public void onInitializeAccessibilityNodeInfoForItem(View view, int position,
            AccessibilityNodeInfo info) {
            super.onInitializeAccessibilityNodeInfoForItem(view, position, info);
            if (is(RnViews.tagOf(this))) {
                notClicked(info);
            }
        }
    }

    /** Offers a screen reader no click on {@code info}. */
    static void notClicked(AccessibilityNodeInfo info) {
        info.setClickable(false);
        info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK);
    }

    /** Makes the value of {@code view} one that is only read, or lets a person change it again. */
    static void set(View view, boolean readOnly) {
        RnViews.Tag tag = RnViews.tagOf(view);
        if (tag == null || tag.readOnly == readOnly) {
            return;
        }
        EditText edit = field(view);
        if (edit == null) {
            // What it shows is what it goes on showing.
            if (view instanceof CompoundButton) {
                tag.checked = ((CompoundButton) view).isChecked();
            } else if (view instanceof SeekBar) {
                tag.value = ((SeekBar) view).getProgress();
            } else if (view instanceof ListView) {
                tag.selected = ((ListView) view).getCheckedItemPosition();
            }
            tag.readOnly = readOnly;
            return;
        }
        List<InputFilter> filters = new ArrayList<>(Arrays.asList(edit.getFilters()));
        if (readOnly) {
            tag.inputType = edit.getInputType();
            tag.readOnly = true;
            // What is being composed is ended as it stands, and was told.
            BaseInputConnection.removeComposingSpans(edit.getText());
            filters.add(new Hold(edit));
            hold(edit);
        } else {
            tag.readOnly = false;
            for (int i = filters.size() - 1; i >= 0; i--) {
                if (filters.get(i) instanceof Hold) {
                    filters.remove(i);
                }
            }
            setInputType(edit, tag.inputType);
        }
        RnViews.refuse(edit);
        edit.setFilters(filters.toArray(new InputFilter[0]));
        if (view instanceof RnStepper) {
            ((RnStepper) view).refresh();
        }
    }

    /**
     * The input type the field {@code edit} has when it may be edited: one
     * that is only read has none, which is what keeps the keyboard away.
     */
    static int inputType(EditText edit) {
        RnViews.Tag tag = RnViews.tagOf(edit);
        return is(tag) ? tag.inputType : edit.getInputType();
    }

    /** Gives {@code edit} an input type, and leaves its font and its caret as they are. */
    static void setInputType(EditText edit, int type) {
        android.graphics.Typeface face = edit.getTypeface();
        int start = edit.getSelectionStart();
        int end = edit.getSelectionEnd();
        RnViews.Tag tag = RnViews.tagOf(edit);
        if (is(tag)) {
            // Android takes the dots away from what was a password's.
            edit.setRawInputType(tag.inputType);
        }
        edit.setInputType(type);
        edit.setTypeface(face);
        if (start >= 0 && end >= 0) {
            edit.setSelection(start, end);
        }
        if (is(tag)) {
            tag.inputType = type;
            hold(edit);
        }
        RnViews.refuse(edit);
    }

    /** Takes from {@code edit} what makes it one to type in. */
    private static void hold(EditText edit) {
        edit.setKeyListener(null);
        // A tap and a held finger go on selecting in it. Android sets the text
        // anew for that, and forgets what there was to undo.
        int start = edit.getSelectionStart();
        int end = edit.getSelectionEnd();
        edit.setTextIsSelectable(true);
        if (start >= 0 && end >= 0) {
            edit.setSelection(start, end);
        }
        if (edit.isFocused()) {
            putKeyboardAway(edit);
        }
    }

    /** The keyboard another field brought up has nothing to type in at {@code view}. */
    static void putKeyboardAway(View view) {
        InputMethodManager keyboard =
            (InputMethodManager) view.getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        keyboard.hideSoftInputFromWindow(view.getWindowToken(), 0);
    }
}
