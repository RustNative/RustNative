package dev.rustnative.android;

import android.app.Activity;
import android.app.DatePickerDialog;
import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Paint;
import android.os.Build;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.AdapterView;
import android.widget.ArrayAdapter;
import android.widget.Button;
import android.widget.CheckBox;
import android.widget.CompoundButton;
import android.widget.DatePicker;
import android.widget.EditText;
import android.widget.HorizontalScrollView;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ListView;
import android.widget.ProgressBar;
import android.widget.RadioButton;
import android.widget.ScrollView;
import android.widget.SeekBar;
import android.widget.Spinner;
import android.widget.Switch;
import android.widget.TextView;
import java.nio.ByteBuffer;
import java.util.Map;
import java.util.WeakHashMap;

/**
 * Creates the platform widget each node kind is realized as, wires its
 * listeners to {@link RnBridge#nativeViewEvent}, and applies the changes
 * Rust makes to it. Every method runs on the main thread, and what a
 * listener reports while Rust is making a change is dropped there
 * ({@code echo.rs}).
 */
final class RnViews {
    private RnViews() {}

    /** Android's version; the suite tries an older one's ways. */
    static int sdk = Build.VERSION.SDK_INT;

    /**
     * What every realized view carries: the number of the activity it is in
     * ({@link RnActivity#window}), its tag, and its kind.
     */
    static final class Tag {
        final long window;
        final int tag;
        final int kind;
        /** The selection Rust last set, for widgets that report it late. */
        int selected = -1;
        /** Whether Rust last set it on (a check box, a radio button, a toggle). */
        boolean checked;
        /** A numeric value Rust last set (a stepper's or a slider's), and a stepper's range. */
        long value;
        long min;
        long max;
        /** Whether a person may not change the value ({@link RnReadOnly}). */
        boolean readOnly;
        /** The input type of a field that is only read, for when it may be edited again. */
        int inputType;
        /** The date Rust last set, as yyyymmdd. */
        int date;
        /** What the connections of keyboards to this view share. */
        final RnTyped.Shared typing = new RnTyped.Shared();
        /** Where a finger went down on a custom text target, while it may be a tap. */
        float downX;
        float downY;
        boolean tapping;
        /** Whether a tap asked for the keyboard, and Android has refused it so far. */
        boolean wantsKeyboard;
        /** A custom text target's caret: left, top, right, bottom (px). */
        float[] caret;
        /** What accessibility services are told of the view (null: nothing said). */
        RnAccess.Delegate access;

        Tag(long window, int tag, int kind) {
            this.window = window;
            this.tag = tag;
            this.kind = kind;
        }
    }

    static Tag tagOf(View view) {
        Object tag = view.getTag();
        return tag instanceof Tag ? (Tag) tag : null;
    }

    static void report(Tag tag, int event, long a, long b, String text) {
        // A prototype that only measures (RnMeasure) is nobody's view.
        if (tag.tag >= 0) {
            RnBridge.nativeViewEvent(tag.window, tag.tag, event, a, b, text);
        }
    }

    // ---- Creation. ----

    /** Creates the view for {@code kind}; {@code argument} is kind-specific (a scroll's axes). */
    static View create(final Activity activity, int kind, long window, int tagNumber, int argument) {
        final Tag tag = new Tag(window, tagNumber, kind);
        View view;
        switch (kind) {
            case Rn.LABEL:
                view = fromTheStart(new TextView(activity));
                break;
            case Rn.BUTTON:
                view = clicks(new Button(activity), tag);
                break;
            case Rn.TEXT_INPUT:
            case Rn.PASSWORD:
            case Rn.MULTILINE:
                view = editText(activity, kind, tag);
                break;
            case Rn.CONTAINER:
                view = new RnLayout(activity);
                break;
            case Rn.SCROLL:
                view = scroll(activity, argument, tag);
                break;
            case Rn.TAB_BAR:
                view = new RnTabs(activity, tag);
                break;
            case Rn.CHECKBOX:
                view = toggles(fromTheStart(new CheckBox(activity)), tag);
                break;
            case Rn.TOGGLE:
                view = toggles(fromTheStart(new Switch(activity)), tag);
                break;
            case Rn.RADIO:
                final RadioButton radio = fromTheStart(new RadioButton(activity));
                radio.setOnClickListener(new View.OnClickListener() {
                    @Override
                    public void onClick(View v) {
                        if (!RnReadOnly.is(tag)) {
                            report(tag, Rn.EV_TOGGLED, 1, 0, null);
                        }
                    }
                });
                radio.setOnCheckedChangeListener(new CompoundButton.OnCheckedChangeListener() {
                    @Override
                    public void onCheckedChanged(CompoundButton b, boolean checked) {
                        RnReadOnly.kept(tag, b, checked);
                    }
                });
                view = radio;
                break;
            case Rn.SLIDER:
                SeekBar seek = new SeekBar(activity);
                seek.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
                    @Override
                    public void onProgressChanged(SeekBar bar, int progress, boolean fromUser) {
                        if (fromUser && RnReadOnly.is(tag)) {
                            put(bar, (int) tag.value, false);
                        } else if (fromUser) {
                            report(tag, Rn.EV_VALUE, progress, 0, null);
                        }
                    }

                    @Override
                    public void onStartTrackingTouch(SeekBar bar) {}

                    @Override
                    public void onStopTrackingTouch(SeekBar bar) {}
                });
                view = seek;
                break;
            case Rn.PROGRESS:
                view = new ProgressBar(activity, null, android.R.attr.progressBarStyleHorizontal);
                break;
            case Rn.SELECT:
                Spinner spinner = new RnReadOnly.Choice(activity);
                spinner.setAdapter(shown(activity));
                ((ArrayAdapter<?>) spinner.getAdapter())
                    .setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item);
                view = spinner;
                break;
            case Rn.LIST_BOX:
                final ListView list = new RnReadOnly.Items(activity);
                list.setChoiceMode(ListView.CHOICE_MODE_SINGLE);
                list.setAdapter(new ArrayAdapter<String>(activity,
                    android.R.layout.simple_list_item_single_choice));
                list.setOnItemClickListener(new AdapterView.OnItemClickListener() {
                    @Override
                    public void onItemClick(AdapterView<?> parent, View v, int position, long id) {
                        if (RnReadOnly.is(tag)) {
                            choose(list, tag.selected);
                        } else {
                            report(tag, Rn.EV_SELECTION, position, 0, null);
                        }
                    }
                });
                view = list;
                break;
            case Rn.DATE:
                final Button date = new Button(activity);
                date.setOnClickListener(new View.OnClickListener() {
                    @Override
                    public void onClick(View v) {
                        if (RnReadOnly.is(tag)) {
                            return;
                        }
                        int current = tag.date;
                        DatePickerDialog dialog = new DatePickerDialog(activity,
                            new DatePickerDialog.OnDateSetListener() {
                                @Override
                                public void onDateSet(DatePicker picker, int y, int m, int d) {
                                    if (!RnReadOnly.is(tag)) {
                                        report(tag, Rn.EV_DATE, y * 10000L + (m + 1) * 100L + d,
                                            0, null);
                                    }
                                }
                            }, current / 10000, (current / 100) % 100 - 1, current % 100);
                        dialog.show();
                    }
                });
                view = date;
                break;
            case Rn.SPINNER:
                view = new RnStepper(activity, tag);
                break;
            case Rn.SEPARATOR:
                View rule = new View(activity);
                TypedValue divider = new TypedValue();
                if (activity.getTheme().resolveAttribute(android.R.attr.listDivider, divider, true)) {
                    rule.setBackgroundResource(divider.resourceId);
                }
                view = rule;
                break;
            case Rn.LINK:
                TextView link = new TextView(activity);
                link.setPaintFlags(link.getPaintFlags() | Paint.UNDERLINE_TEXT_FLAG);
                link.setTextColor(link.getLinkTextColors());
                link.setClickable(true);
                link.setFocusable(true);
                view = clicks(fromTheStart(link), tag);
                break;
            case Rn.IMAGE:
                ImageView image = new ImageView(activity);
                image.setScaleType(ImageView.ScaleType.FIT_CENTER);
                view = image;
                break;
            case Rn.CANVAS:
                view = new RnCanvasView(activity, tag);
                break;
            case Rn.SURFACE:
                view = new RnSurfaceView(activity, tag);
                break;
            default:
                view = new View(activity);
                break;
        }
        view.setTag(tag);
        if (kind != Rn.SCROLL) {
            view.setOnFocusChangeListener(new View.OnFocusChangeListener() {
                @Override
                public void onFocusChange(View v, boolean focused) {
                    if (!focused) {
                        RnInput.giveUp(v);
                    } else if (v instanceof EditText && RnReadOnly.is(tag)) {
                        RnReadOnly.putKeyboardAway(v);
                    }
                    report(tag, focused ? Rn.EV_FOCUS : Rn.EV_BLUR, 0, 0, null);
                }
            });
        }
        return view;
    }

    private static View clicks(View view, final Tag tag) {
        view.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                report(tag, Rn.EV_CLICK, 0, 0, null);
            }
        });
        return view;
    }

    private static View toggles(CompoundButton button, final Tag tag) {
        button.setOnCheckedChangeListener(new CompoundButton.OnCheckedChangeListener() {
            @Override
            public void onCheckedChanged(CompoundButton b, boolean checked) {
                if (!RnReadOnly.kept(tag, b, checked)) {
                    report(tag, Rn.EV_TOGGLED, checked ? 1 : 0, 0, null);
                }
            }
        });
        return button;
    }

    private static View editText(Context context, int kind, final Tag tag) {
        EditText edit = new EditText(context);
        if (kind == Rn.MULTILINE) {
            edit.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE);
            edit.setGravity(Gravity.TOP | Gravity.START);
            edit.setSingleLine(false);
        } else {
            edit.setSingleLine(true);
            setMasked(edit, kind == Rn.PASSWORD);
        }
        edit.addTextChangedListener(new TextWatcher() {
            @Override
            public void beforeTextChanged(CharSequence s, int start, int count, int after) {}

            @Override
            public void onTextChanged(CharSequence s, int start, int before, int count) {}

            @Override
            public void afterTextChanged(Editable s) {
                if (!RnReadOnly.is(tag)) {
                    report(tag, Rn.EV_TEXT, 0, 0, s.toString());
                }
            }
        });
        return edit;
    }

    private static View scroll(Context context, int axes, final Tag tag) {
        final RnLayout content = new RnLayout(context);
        View.OnScrollChangeListener listener = new View.OnScrollChangeListener() {
            @Override
            public void onScrollChange(View v, int x, int y, int oldX, int oldY) {
                int[] offset = scrollOffset(scrollRoot(v));
                report(tag, Rn.EV_SCROLL, offset[0], offset[1], null);
            }
        };
        switch (axes) {
            case 1: {
                HorizontalScrollView horizontal = new HorizontalScrollView(context);
                horizontal.setFillViewport(true);
                horizontal.addView(content, new ViewGroup.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.MATCH_PARENT));
                horizontal.setOnScrollChangeListener(listener);
                return horizontal;
            }
            case 3: {
                ScrollView vertical = new ScrollView(context);
                vertical.setFillViewport(true);
                HorizontalScrollView horizontal = new HorizontalScrollView(context);
                horizontal.setFillViewport(true);
                horizontal.addView(content, new ViewGroup.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));
                vertical.addView(horizontal, new ViewGroup.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));
                vertical.setOnScrollChangeListener(listener);
                horizontal.setOnScrollChangeListener(listener);
                return vertical;
            }
            default: {
                ScrollView vertical = new ScrollView(context);
                vertical.setFillViewport(true);
                vertical.addView(content, new ViewGroup.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
                vertical.setOnScrollChangeListener(listener);
                return vertical;
            }
        }
    }

    /** The outermost scroll view of a scroll container, from any of its parts. */
    static View scrollRoot(View view) {
        if (view instanceof HorizontalScrollView && view.getParent() instanceof ScrollView) {
            return (View) view.getParent();
        }
        return view;
    }

    /** The layout a scroll container's children go into. */
    static RnLayout scrollContent(View scroll) {
        View inner = ((ViewGroup) scroll).getChildAt(0);
        if (inner instanceof HorizontalScrollView) {
            inner = ((ViewGroup) inner).getChildAt(0);
        }
        return (RnLayout) inner;
    }

    /** Where a scroll container is scrolled to, as x and y. */
    static int[] scrollOffset(View scroll) {
        View inner = ((ViewGroup) scroll).getChildAt(0);
        if (inner instanceof HorizontalScrollView) {
            return new int[] {inner.getScrollX(), scroll.getScrollY()};
        }
        return new int[] {scroll.getScrollX(), scroll.getScrollY()};
    }

    /**
     * Scrolls a scroll container to {@code (x, y)} in content that was just
     * sized and placed anew, to go on showing what it shows. The content is
     * laid out here: scrolling stops at the size it was last laid out at,
     * and a frame drawn in between would show neither place. A fling, or a
     * scroll still running, goes by where it began, so it ends; a finger's
     * drag goes by how far it moved, and goes on. The scroll view is laid out
     * with its content, where it was just placed: it scrolls no further than
     * its size lets it, and from right to left the start is as far as it goes.
     */
    static void rebase(View scroll, int x, int y) {
        View inner = ((ViewGroup) scroll).getChildAt(0);
        RnLayout.Params at = (RnLayout.Params) scroll.getLayoutParams();
        scroll.measure(View.MeasureSpec.makeMeasureSpec(at.width, View.MeasureSpec.EXACTLY),
            View.MeasureSpec.makeMeasureSpec(at.height, View.MeasureSpec.EXACTLY));
        scroll.layout(at.x, at.y, at.x + at.width, at.y + at.height);
        scrollTo(scroll, x, y);
        endScroll(inner);
        endScroll(scroll);
    }

    /**
     * Ends the scroll that {@code view} is running, if it is a scroll view.
     * {@code smoothScrollBy} ends it only within 250 ms of the last call;
     * after that it starts one of 250 ms to where the view stands, which
     * would undo every scroll made meanwhile. The second call is always
     * within that time of the first, and ends what that started.
     */
    private static void endScroll(View view) {
        for (int call = 0; call < 2; call++) {
            if (view instanceof HorizontalScrollView) {
                ((HorizontalScrollView) view).smoothScrollBy(0, 0);
            } else if (view instanceof ScrollView) {
                ((ScrollView) view).smoothScrollBy(0, 0);
            }
        }
    }

    /** Scrolls a scroll container to {@code (x, y)}. */
    static void scrollTo(View scroll, int x, int y) {
        View inner = ((ViewGroup) scroll).getChildAt(0);
        if (inner instanceof HorizontalScrollView) {
            inner.scrollTo(x, 0);
            scroll.scrollTo(0, y);
        } else {
            scroll.scrollTo(x, y);
        }
    }


    // ---- Hit testing (input). ----

    /**
     * The deepest realized view under {@code (x, y)} in {@code root}'s
     * pixels: its tag and the point in its own pixels, or tag -1.
     */
    static int[] hitTest(View root, float x, float y) {
        int[] found = deepest(root, x, y);
        return found != null ? found : new int[] {-1, 0, 0};
    }

    private static int[] deepest(View view, float x, float y) {
        if (view.getVisibility() != View.VISIBLE || x < 0 || y < 0 || x >= view.getWidth()
            || y >= view.getHeight()) {
            return null;
        }
        if (view instanceof ViewGroup) {
            ViewGroup group = (ViewGroup) view;
            for (int i = group.getChildCount() - 1; i >= 0; i--) {
                View child = group.getChildAt(i);
                float childX = x + group.getScrollX() - child.getLeft() - child.getTranslationX();
                float childY = y + group.getScrollY() - child.getTop() - child.getTranslationY();
                int[] found = deepest(child, childX, childY);
                if (found != null) {
                    return found;
                }
            }
        }
        Tag tag = tagOf(view);
        if (tag != null && tag.tag >= 0) {
            return new int[] {tag.tag, Math.round(x), Math.round(y)};
        }
        return null;
    }

    /** {@code (x, y)} in {@code root}'s pixels, in {@code view}'s pixels. */
    static int[] toLocal(View root, View view, float x, float y) {
        float localX = x;
        float localY = y;
        View current = view;
        while (current != null && current != root) {
            localX -= current.getLeft() + current.getTranslationX();
            localY -= current.getTop() + current.getTranslationY();
            if (!(current.getParent() instanceof View)) {
                break;
            }
            View parent = (View) current.getParent();
            localX += parent.getScrollX();
            localY += parent.getScrollY();
            current = parent;
        }
        return new int[] {Math.round(localX), Math.round(localY)};
    }

    /** Stops every ancestor of {@code view} intercepting the current touch sequence. */
    static void claimSequence(View view) {
        if (view.getParent() != null) {
            view.getParent().requestDisallowInterceptTouchEvent(true);
        }
    }

    // ---- Drag and drop. ----

    /** The pointer icon a hovering mouse or stylus shows (0: the view's own). */
    static void setCursor(View view, int type) {
        if (android.os.Build.VERSION.SDK_INT >= 24) {
            view.setPointerIcon(type == 0 ? null
                : android.view.PointerIcon.getSystemIcon(view.getContext(), type));
        }
    }

    /** Whether the view shows system pointer icon {@code type} (tests read it). */
    static boolean showsCursor(View view, int type) {
        return android.os.Build.VERSION.SDK_INT >= 24 && view.getPointerIcon() != null
            && view.getPointerIcon().equals(android.view.PointerIcon.getSystemIcon(view.getContext(), type));
    }

    /**
     * Makes {@code view} a drop target (or not). Each step of a drag over it
     * is reported as {@code Rn.EV_DRAG} with {@code a} 1 enter, 2 over,
     * 3 leave, 4 drop, the position packed in {@code b}, and a drop's data
     * as {@link RnDocuments#dropped} describes it.
     */
    static void setDropTarget(final View view, boolean on) {
        final Tag tag = tagOf(view);
        if (!on || tag == null) {
            view.setOnDragListener(null);
            return;
        }
        view.setOnDragListener(new View.OnDragListener() {
            @Override
            public boolean onDrag(View v, android.view.DragEvent event) {
                long position = ((long) Math.round(event.getX()) << 32)
                    | (Math.round(event.getY()) & 0xffffffffL);
                switch (event.getAction()) {
                    case android.view.DragEvent.ACTION_DRAG_STARTED:
                        return true;
                    case android.view.DragEvent.ACTION_DRAG_ENTERED:
                        RnBridge.nativeViewEvent(tag.window, tag.tag, Rn.EV_DRAG, 1, position, null);
                        return true;
                    case android.view.DragEvent.ACTION_DRAG_LOCATION:
                        RnBridge.nativeViewEvent(tag.window, tag.tag, Rn.EV_DRAG, 2, position, null);
                        return true;
                    case android.view.DragEvent.ACTION_DRAG_EXITED:
                        RnBridge.nativeViewEvent(tag.window, tag.tag, Rn.EV_DRAG, 3, 0, null);
                        return true;
                    case android.view.DragEvent.ACTION_DROP: {
                        if (v.getContext() instanceof Activity) {
                            ((Activity) v.getContext()).requestDragAndDropPermissions(event);
                        }
                        RnBridge.nativeViewEvent(tag.window, tag.tag, Rn.EV_DRAG, 4, position,
                            RnDocuments.dropped(v.getContext(), event.getClipData()));
                        return true;
                    }
                    default:
                        return true;
                }
            }
        });
    }

    // ---- Changes. ----

    static void setText(View view, String text) {
        if (view instanceof RnStepper) {
            return;
        }
        if (view instanceof TextView) {
            TextView textView = (TextView) view;
            if (!textView.getText().toString().equals(text)) {
                if (view instanceof EditText) {
                    EditText edit = (EditText) view;
                    int at = Math.min(edit.getSelectionEnd(), text.length());
                    edit.setText(text);
                    edit.setSelection(Math.max(0, at));
                } else {
                    textView.setText(text);
                }
            }
        }
    }

    /**
     * Gives a single-line field its text, masked or not. One that is no
     * longer masked is emptied first, unless what it holds is what it shall
     * show.
     */
    static void setSecret(View view, boolean masked, String text) {
        EditText edit = (EditText) view;
        if (!masked && !edit.getText().toString().equals(text)
            && edit.getTransformationMethod()
                instanceof android.text.method.PasswordTransformationMethod) {
            edit.setText("");
        }
        setMasked(view, masked);
        setText(view, text);
    }

    /**
     * Masks a single-line field, or shows its text again. A password's
     * input type is what makes the text dots, keeps it out of the
     * clipboard, the keyboard's learning, and other processes' view of the
     * field, and says "password" to a screen reader.
     */
    static void setMasked(View view, boolean masked) {
        EditText edit = (EditText) view;
        int type = InputType.TYPE_CLASS_TEXT
            | (masked ? InputType.TYPE_TEXT_VARIATION_PASSWORD : 0);
        if (RnReadOnly.inputType(edit) == type) {
            return;
        }
        RnReadOnly.setInputType(edit, type);
    }

    /**
     * Takes off {@code view} what the row leaving it put there, and answers
     * whether another row may have the view (`realization.rs`, `park`). No
     * mapper runs. Not one the person is in, which is typing or being read
     * there; nor one holding a secret, or anything typed it cannot be
     * emptied of. {@code mapped}: a mapper may run instead of the code that
     * would write the next row's text.
     */
    static boolean undress(View view, boolean mapped) {
        Tag tag = tagOf(view);
        if (tag == null || tag.kind == Rn.PASSWORD || view.hasFocus() || !RnAccess.clear(view)) {
            return false;
        }
        tag.caret = null;
        if (view instanceof EditText) {
            EditText edit = (EditText) view;
            if (edit.getTransformationMethod()
                instanceof android.text.method.PasswordTransformationMethod) {
                return false;
            }
            // Setting the text also forgets what could be undone.
            edit.setText("");
            if (edit.length() != 0) {
                return false;
            }
        } else if (mapped) {
            setText(view, "");
        }
        if (view instanceof ListView) {
            ((ListView) view).setSelection(0);
        } else if (tag.kind == Rn.SCROLL) {
            scrollTo(view, 0, 0);
        }
        return true;
    }

    static void setHint(View view, String hint) {
        if (view instanceof TextView) {
            ((TextView) view).setHint(hint);
        }
    }

    static void setChecked(View view, boolean checked) {
        Tag tag = tagOf(view);
        if (tag != null) {
            tag.checked = checked;
        }
        if (view instanceof CompoundButton && ((CompoundButton) view).isChecked() != checked) {
            ((CompoundButton) view).setChecked(checked);
        }
    }

    static void setRange(View view, long min, long max, long value) {
        if (view instanceof SeekBar) {
            SeekBar seek = (SeekBar) view;
            int low = (int) Math.max(Integer.MIN_VALUE, min);
            int high = (int) Math.min(Integer.MAX_VALUE, max);
            boolean ranged = seek.getMin() != low || seek.getMax() != high;
            if (seek.getMin() != low) {
                seek.setMin(low);
            }
            if (seek.getMax() != high) {
                seek.setMax(high);
            }
            put(seek, (int) Math.max(low, Math.min(high, value)), ranged);
            Tag tag = tagOf(view);
            if (tag != null) {
                tag.value = seek.getProgress();
            }
        } else if (view instanceof RnStepper) {
            ((RnStepper) view).set(min, max, value);
        }
    }

    /**
     * Puts {@code bar} at {@code value}. A key or a screen reader has the
     * thumb glide to where it wants it, and before Android 12 the glide goes
     * on when the value is put back, and leaves the thumb where the value is
     * not. Only another glide ends it there: one that has nowhere to go. The
     * same goes for a value that stays in a range that is another now ({@code
     * ranged}): a glide goes to its place in the old one.
     */
    private static void put(SeekBar bar, int value, boolean ranged) {
        if (bar.getProgress() == value && !ranged) {
            return;
        }
        bar.setProgress(value);
        if (sdk < 31) {
            // A glide to where it is already is none; so aside, and back.
            bar.setProgress(value > bar.getMin() ? value - 1 : value + 1, true);
            bar.setProgress(value, true);
        }
    }

    static void setProgress(View view, int percent) {
        ProgressBar bar = (ProgressBar) view;
        if (percent < 0) {
            bar.setIndeterminate(true);
        } else {
            bar.setIndeterminate(false);
            bar.setMax(100);
            bar.setProgress(percent);
        }
    }

    @SuppressWarnings("unchecked")
    static void setOptions(View view, String[] options, int selected) {
        Tag tag = tagOf(view);
        if (view instanceof RnTabs) {
            ((RnTabs) view).set(options, selected);
            return;
        }
        AdapterView<?> adapterView = (AdapterView<?>) view;
        ArrayAdapter<String> adapter = (ArrayAdapter<String>) adapterView.getAdapter();
        boolean same = adapter.getCount() == options.length;
        for (int i = 0; same && i < options.length; i++) {
            same = options[i].equals(adapter.getItem(i));
        }
        if (!same) {
            adapter.clear();
            adapter.addAll(options);
            adapter.notifyDataSetChanged();
        }
        select(tag, view, selected);
        if (view instanceof Spinner) {
            if (selected >= 0 && ((Spinner) view).getSelectedItemPosition() != selected) {
                ((Spinner) view).setSelection(selected, false);
            }
        } else if (view instanceof ListView) {
            choose((ListView) view, selected);
        }
    }

    /** Notes that {@code selected} is the chosen item of {@code view} (-1: none). */
    static void select(Tag tag, View view, int selected) {
        if (tag == null) {
            return;
        }
        boolean blank = tag.selected < 0 != selected < 0;
        tag.selected = selected;
        if (blank && view instanceof Spinner) {
            // It keeps the view of the item it stands at.
            ((ArrayAdapter<?>) ((Spinner) view).getAdapter()).notifyDataSetChanged();
        }
    }

    /** Marks the item {@code selected} of {@code list} as the chosen one (-1: none). */
    private static void choose(ListView list, int selected) {
        if (selected >= 0) {
            list.setItemChecked(selected, true);
        } else {
            list.clearChoices();
            list.requestLayout();
        }
    }

    static void setDate(View view, int year, int month, int day, String label) {
        Tag tag = tagOf(view);
        if (tag != null) {
            tag.date = year * 10000 + month * 100 + day;
        }
        setText(view, label);
    }

    /** Shows {@code width} × {@code height} premultiplied RGBA pixels. */
    static void setImage(View view, int width, int height, byte[] pixels) {
        if (width <= 0 || height <= 0) {
            ((ImageView) view).setImageDrawable(null);
            return;
        }
        Bitmap bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888);
        bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(pixels));
        ((ImageView) view).setImageBitmap(bitmap);
    }

    static void setEnabled(View view, boolean enabled) {
        if (view.isEnabled() != enabled) {
            enable(view, enabled);
            if (view instanceof ViewGroup && !(view instanceof RnLayout)) {
                ViewGroup group = (ViewGroup) view;
                for (int i = 0; i < group.getChildCount(); i++) {
                    enable(group.getChildAt(i), enabled);
                }
                if (view instanceof RnStepper) {
                    ((RnStepper) view).refresh();
                }
            }
        }
    }

    /**
     * What took the focus and is disabled, before Android 9: how it took it
     * ({@link View#getFocusable}), and whether by a tap too. Main thread.
     */
    private static final Map<View, int[]> DISABLED = new WeakHashMap<>();

    /**
     * Enables or disables {@code view}. From Android 9 on a disabled view
     * takes no focus, and loses what it had. Before, an arrow key or a screen
     * reader gives it the focus as any other, and Enter then uses it: there it
     * is one that takes none until it is enabled again.
     */
    static void enable(View view, boolean enabled) {
        view.setEnabled(enabled);
        if (enabled) {
            int[] took = DISABLED.remove(view);
            if (took != null) {
                view.setFocusable(took[0]);
                if (took[1] != 0) {
                    view.setFocusableInTouchMode(true);
                }
            }
        } else if (sdk < 28 && !DISABLED.containsKey(view)) {
            // A list says it takes none while it has no rows.
            boolean list = view instanceof AdapterView;
            boolean touch = view instanceof ListView || view.isFocusableInTouchMode();
            DISABLED.put(view, new int[] {
                list ? View.FOCUSABLE : view.getFocusable(), touch ? 1 : 0});
            refuse(view);
        }
    }

    /**
     * Has {@code view} take no focus while it is disabled where it would
     * ({@link #enable}): said again after what makes a field take it, as a new
     * input type or a text that may be selected does.
     */
    static void refuse(View view) {
        if (DISABLED.containsKey(view)) {
            view.setFocusable(false);
        }
    }

    static void setVisible(View view, boolean visible) {
        int visibility = visible ? View.VISIBLE : View.GONE;
        if (view.getVisibility() != visibility) {
            view.setVisibility(visibility);
        }
    }

    static void setAlpha(View view, float alpha) {
        if (view.getAlpha() != alpha) {
            view.setAlpha(alpha);
        }
    }

    /** Whether {@code view} has input focus. */
    static boolean hasFocus(View view) {
        return view.isFocused();
    }

    /**
     * The number of the node's view that has the focus under {@code root};
     * -1 for none, for a scroll container, and for a view that is no node's.
     */
    static int focusedTag(View root) {
        View focused = root.findFocus();
        if (focused != null && focused.getParent() instanceof RnTabs) {
            focused = (View) focused.getParent();
        }
        Tag tag = focused == null ? null : tagOf(focused);
        return tag == null || tag.kind == Rn.SCROLL ? -1 : tag.tag;
    }

    /** Gives {@code view} input focus. */
    static void focus(View view) {
        View stop = view instanceof RnTabs ? ((RnTabs) view).stop() : null;
        if (stop != null) {
            stop.requestFocus();
            return;
        }
        if (!view.isFocusable() && !DISABLED.containsKey(view)) {
            view.setFocusable(true);
        }
        view.requestFocus();
    }

    /**
     * Whether a container or a canvas can take the focus: with keys, and,
     * when it takes {@code text}, by a tap too ({@link RnInput#touched}).
     */
    static void setFocusable(View view, boolean focusable, boolean text) {
        if (DISABLED.containsKey(view)) {
            // Asked again when it is enabled, which comes first.
            return;
        }
        boolean touch = focusable && text;
        if (view instanceof RnCanvasView && !touch && !view.isFocusableInTouchMode()) {
            // Not a text target, before or now: as it was.
            return;
        }
        if (view.isFocusable() != focusable) {
            view.setFocusable(focusable);
        }
        if (view.isFocusableInTouchMode() != touch) {
            view.setFocusableInTouchMode(touch);
        }
    }

    /**
     * Has {@code view} lay out from right to left or from left to right. A
     * {@code HorizontalScrollView} told the first goes to its other end when
     * it is first laid out, wherever it was put before: it is told the
     * second always, and its content which it is (`ContentPlace`).
     */
    static void setDirection(View view, boolean rightToLeft) {
        int direction = rightToLeft ? View.LAYOUT_DIRECTION_RTL : View.LAYOUT_DIRECTION_LTR;
        View inner = view instanceof ScrollView ? ((ViewGroup) view).getChildAt(0) : view;
        if (inner instanceof HorizontalScrollView
            && ((ViewGroup) inner).getChildAt(0) instanceof RnLayout) {
            layOutFrom(inner, View.LAYOUT_DIRECTION_LTR);
            layOutFrom(((ViewGroup) inner).getChildAt(0), direction);
            if (inner == view) {
                return;
            }
        }
        layOutFrom(view, direction);
    }

    /**
     * Tells {@code view} its direction, also when it reads that way already:
     * it may only inherit it, and would turn with the view it is in.
     */
    private static void layOutFrom(View view, int direction) {
        view.setLayoutDirection(direction);
    }

    /**
     * Has {@code text} begin where its view does, each line of it: at the
     * right in one that lays out from right to left, whatever the letters,
     * as in a browser. Android goes by the first letter otherwise. Not for a
     * field, whose caret goes where its first letter is typed, as in every
     * field of the system.
     */
    private static <T extends TextView> T fromTheStart(T text) {
        text.setTextAlignment(View.TEXT_ALIGNMENT_VIEW_START);
        return text;
    }

    /**
     * What a select shows of its options. The rows it drops down, and those
     * of a list, are {@code CheckedTextView}s, which begin where their view
     * does by their own style.
     */
    private static ArrayAdapter<String> shown(Context context) {
        return new ArrayAdapter<String>(context, android.R.layout.simple_spinner_item) {
            @Override
            public View getView(int position, View old, ViewGroup parent) {
                TextView view = fromTheStart((TextView) super.getView(position, old, parent));
                Tag tag = tagOf(parent);
                if (tag != null && tag.selected < 0) {
                    // A spinner always stands at an item.
                    view.setText("");
                }
                return view;
            }
        };
    }

    /** The view's rectangle in its parent, in pixels: left, top, width, height. */
    static int[] frame(View view) {
        return new int[] {view.getLeft(), view.getTop(), view.getWidth(), view.getHeight()};
    }

    /** The view's position on screen, in pixels. */
    static int[] screenPosition(View view) {
        int[] at = new int[2];
        view.getLocationOnScreen(at);
        return at;
    }

    /** The class name of a view, for inspection and tests. */
    static String className(View view) {
        return view.getClass().getName();
    }

    // ---- Inspection (`inspect.rs`). ----

    /** {@code view}'s bounds in {@code root}, in pixels. */
    static int[] boundsIn(View view, View root) {
        int[] at = new int[2];
        int[] origin = new int[2];
        view.getLocationInWindow(at);
        root.getLocationInWindow(origin);
        return new int[] {at[0] - origin[0], at[1] - origin[1], view.getWidth(), view.getHeight()};
    }

    /** A view's class and identity hash code (its handle, as the inspector shows it). */
    static String[] identify(View view) {
        return new String[] {view.getClass().getName(),
            String.format("0x%08x", System.identityHashCode(view))};
    }

    /** Shows the inspection overlay over {@code root} (creating it when {@code existing} is null). */
    static View overlay(View root, View existing, byte[] commands) {
        View overlay = existing;
        if (overlay == null) {
            overlay = new RnCanvasView(root.getContext(), null);
            overlay.setClickable(false);
            overlay.setFocusable(false);
            overlay.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS);
            ((android.view.ViewGroup) root).addView(overlay);
        }
        RnLayout.place(overlay, 0, 0, root.getWidth(), root.getHeight());
        overlay.bringToFront();
        RnCanvasView.setCommands(overlay, commands);
        return overlay;
    }

    static void removeOverlay(View root, View overlay) {
        ((android.view.ViewGroup) root).removeView(overlay);
    }

    /** Sets a view's tooltip (a mapper's example; API 26+). */
    static void setTooltip(View view, String text) {
        view.setTooltipText(text);
    }

    /** A view's tooltip (tests read it). */
    static String tooltip(View view) {
        CharSequence text = view.getTooltipText();
        return text == null ? null : text.toString();
    }

    static String text(View view) {
        return view instanceof TextView ? ((TextView) view).getText().toString() : null;
    }

    /** Lays the view's subtree out now (tests and the inspector read geometry). */
    static void layoutNow(View view) {
        View root = view.getRootView();
        root.measure(View.MeasureSpec.makeMeasureSpec(root.getWidth(), View.MeasureSpec.EXACTLY),
            View.MeasureSpec.makeMeasureSpec(root.getHeight(), View.MeasureSpec.EXACTLY));
        root.layout(root.getLeft(), root.getTop(), root.getRight(), root.getBottom());
    }

    /** A plain linear row, used by composite controls. */
    static LinearLayout row(Context context) {
        LinearLayout row = new LinearLayout(context);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(Gravity.CENTER_VERTICAL);
        return row;
    }
}
