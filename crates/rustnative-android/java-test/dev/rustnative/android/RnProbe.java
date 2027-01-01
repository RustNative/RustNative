package dev.rustnative.android;

import android.app.Activity;
import android.content.Intent;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.graphics.drawable.StateListDrawable;
import android.net.Uri;
import android.os.Build;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.View;
import android.widget.TextView;
import java.io.File;
import java.lang.ref.WeakReference;
import java.util.ArrayList;
import java.util.List;

/**
 * Reads back what the backend applied to a view, for the device suite and
 * the inspector: the realized style, not the requested one.
 */
final class RnProbe {
    private RnProbe() {}

    /**
     * What the application's context answers a thread without a looper for
     * each system service that {@link RnServices} asks it for: the failures.
     */
    static String servicesOffTheMainThread() throws InterruptedException {
        final StringBuilder failures = new StringBuilder();
        Thread asks = new Thread(() -> {
            for (Class<?> service : new Class<?>[] {android.content.ClipboardManager.class,
                android.app.NotificationManager.class, android.content.pm.ShortcutManager.class,
                android.net.ConnectivityManager.class, android.os.BatteryManager.class,
                android.app.job.JobScheduler.class, android.app.ActivityManager.class}) {
                try {
                    if (RnServices.context().getSystemService(service) == null) {
                        failures.append(service.getName()).append(": none\n");
                    }
                } catch (RuntimeException e) {
                    failures.append(service.getName()).append(": ").append(e).append('\n');
                }
            }
        });
        asks.start();
        asks.join();
        return failures.toString();
    }

    /**
     * Shows the soft keyboard in {@code view}'s window for no view in it, if
     * Android has a way to: the window's insets, from Android 16. Before,
     * they too show it only for a view that is typed in
     * ({@code InputMethodManager.requestImeShow}).
     */
    static boolean showKeyboard(View view) {
        if (Build.VERSION.SDK_INT < 36) {
            return false;
        }
        view.getWindowInsetsController().show(android.view.WindowInsets.Type.ime());
        return true;
    }

    /** Whether {@code view}'s window has the soft keyboard; before Android 11 it is not told. */
    static boolean hasKeyboard(View view) {
        if (Build.VERSION.SDK_INT < 30) {
            return true;
        }
        android.view.WindowInsets insets = view.getRootWindowInsets();
        return insets != null && insets.isVisible(android.view.WindowInsets.Type.ime());
    }

    private static View watched;
    private static int went;

    /** Counts from now on how often the soft keyboard goes from {@code view}'s window. */
    static void watchKeyboard(final View view) {
        watched = view;
        went = 0;
        final android.view.Choreographer frames = android.view.Choreographer.getInstance();
        frames.postFrameCallback(new android.view.Choreographer.FrameCallback() {
            private boolean had = hasKeyboard(view);

            @Override
            public void doFrame(long nanos) {
                if (watched != view) {
                    return;
                }
                boolean has = hasKeyboard(view);
                if (had && !has) {
                    went++;
                }
                had = has;
                frames.postFrameCallback(this);
            }
        });
    }

    /** Ends {@link #watchKeyboard}; how often the keyboard went. */
    static int keyboardWent() {
        watched = null;
        return went;
    }

    private static android.app.Dialog hostsDialog;
    /** What {@link #hostsField} put in the window, and what in it is typed in. */
    private static View hostsView;
    private static View hostsField;

    /**
     * Something to type in that is not the application's: a field
     * {@code beside} its root, as where it is shown in another's screen; one
     * in a dialog {@code over} it, which has the keyboard as it opens; or a
     * text target in {@code another root} of the framework's in the window.
     */
    static View hostsField(Activity activity, String where) {
        float dp = activity.getResources().getDisplayMetrics().density;
        int width = Math.round(200 * dp);
        int height = Math.round(56 * dp);
        if (where.equals("another root")) {
            // A number that no window of the application has.
            RnLayout root = new RnLayout(activity);
            root.becomeRoot(-1);
            hostsView = root;
            hostsField = RnViews.create(activity, Rn.CONTAINER, -1, 1, 0);
            hostsField.setFocusable(true);
            hostsField.setFocusableInTouchMode(true);
            RnLayout.insert(root, hostsField, -1);
            RnLayout.place(hostsField, 0, 0, width, height);
        } else {
            hostsView = hostsField = new android.widget.EditText(activity);
        }
        android.widget.FrameLayout.LayoutParams at =
            new android.widget.FrameLayout.LayoutParams(width, height);
        if (where.equals("over")) {
            hostsDialog = new android.app.Dialog(activity);
            hostsDialog.setContentView(hostsView, at);
            hostsDialog.setCanceledOnTouchOutside(false);
            hostsDialog.getWindow().setSoftInputMode(android.view.WindowManager.LayoutParams
                .SOFT_INPUT_STATE_ALWAYS_VISIBLE);
            hostsField.requestFocus();
            hostsDialog.show();
        } else {
            at.topMargin = Math.round(220 * dp);
            activity.addContentView(hostsView, at);
        }
        return hostsField;
    }

    /** Whether what {@link #hostsField} made is there to be tapped. */
    static boolean hostsFieldIsThere() {
        return hostsField.getWidth() > 0 && hostsField.hasWindowFocus();
    }

    /** Takes what {@link #hostsField} made away again. */
    static void endHostsField() {
        if (hostsDialog != null) {
            hostsDialog.dismiss();
            hostsDialog = null;
        } else if (hostsView != null) {
            ((android.view.ViewGroup) hostsView.getParent()).removeView(hostsView);
        }
        hostsView = null;
        hostsField = null;
    }

    /** {@code RnServices.documentOut} for the suite's own provider, which that refuses. */
    static String documentOut(String uri, String file) {
        return RnDocuments.copyOut(RnServices.context(), android.net.Uri.parse(uri), file);
    }

    /** {@code RnServices.documentIn} for the suite's own provider. */
    static String documentIn(String uri, String file) {
        return RnDocuments.copyIn(RnServices.context(), android.net.Uri.parse(uri), file);
    }

    /** What becomes of the next {@code times} writes to the suite's document ({@link RnTestProvider}). */
    static void documentFault(String fault, int times, int after) {
        RnTestProvider.fault(fault, times, after);
    }

    /**
     * Has another process take a notification's id, and ends it at once, as
     * the system may. The process it was, and the id.
     */
    static int[] notificationOfAnotherRun() throws Exception {
        // Android 8 may hand out the provider of the process that was just
        // ended, for as long as it has not heard of the end.
        for (int waited = 0; ; waited += 20) {
            try {
                return askAnotherRun();
            } catch (android.os.DeadObjectException e) {
                if (waited >= 10000) {
                    throw e;
                }
                android.os.SystemClock.sleep(20);
            }
        }
    }

    private static int[] askAnotherRun() throws Exception {
        Uri writer = Uri.parse("content://" + RnServices.packageName() + ".rn.writer");
        try (android.content.ContentProviderClient client = RnServices.context()
                 .getContentResolver().acquireUnstableContentProviderClient(writer)) {
            android.os.Bundle taken = client.call("notification", null, null);
            int process = taken.getInt("process");
            android.os.Process.killProcess(process);
            // Until it is gone, the next run would be the same one.
            for (int waited = 0; waited < 10000 && new File("/proc/" + process).exists(); waited += 20) {
                android.os.SystemClock.sleep(20);
            }
            return new int[] {process, taken.getInt("id")};
        }
    }

    /** Each sheet of the PDF {@code path}: how many lines have ink, how many dots, how many outside the text. */
    static int[] inked(String path) throws java.io.IOException {
        try (android.os.ParcelFileDescriptor file = android.os.ParcelFileDescriptor.open(
                 new File(path), android.os.ParcelFileDescriptor.MODE_READ_ONLY);
             android.graphics.pdf.PdfRenderer pdf = new android.graphics.pdf.PdfRenderer(file)) {
            int[] inked = new int[3 * pdf.getPageCount()];
            for (int sheet = 0; sheet < pdf.getPageCount(); sheet++) {
                try (android.graphics.pdf.PdfRenderer.Page page = pdf.openPage(sheet)) {
                    int width = page.getWidth();
                    int height = page.getHeight();
                    android.graphics.Bitmap paper = android.graphics.Bitmap.createBitmap(
                        2 * width, 2 * height, android.graphics.Bitmap.Config.ARGB_8888);
                    paper.eraseColor(0xffffffff);
                    page.render(paper, null, null, android.graphics.pdf.PdfRenderer.Page.RENDER_MODE_FOR_PRINT);
                    java.util.Set<Integer> lines = new java.util.HashSet<>();
                    for (int y = 0; y < paper.getHeight(); y++) {
                        for (int x = 0; x < paper.getWidth(); x++) {
                            if ((paper.getPixel(x, y) & 0xff) < 0x80) {
                                // A line's ink is around its baseline, the
                                // first at 56 and each 15 further down.
                                lines.add((y / 2 - 45) / 15);
                                inked[3 * sheet + 1]++;
                                if (x / 2 < 50 || x / 2 > width - 50 || y / 2 > height - 50) {
                                    inked[3 * sheet + 2]++;
                                }
                            }
                        }
                    }
                    inked[3 * sheet] = lines.size();
                }
            }
            return inked;
        }
    }

    /** Has the accessibility model say things as Android {@code sdk} is told them (0: as this one is). */
    static void accessibleAs(int sdk) {
        RnAccess.sdk = sdk == 0 ? Build.VERSION.SDK_INT : sdk;
    }

    /** The nodes {@link #told} made, kept as Android keeps the ones it uses again. */
    private static final List<android.view.accessibility.AccessibilityNodeInfo> NODES =
        new ArrayList<>();

    /**
     * What a service is told of {@code view}, or of the field in it: its
     * text, whether that is a password, the selection, the hint, whether that
     * is what is shown, how many links are in the text, the description, and
     * all of it as Android writes it.
     */
    static String[] told(View view) {
        android.view.accessibility.AccessibilityNodeInfo info =
            (view instanceof TextView ? view : field(view)).createAccessibilityNodeInfo();
        NODES.add(info);
        CharSequence text = info.getText();
        int links = text instanceof android.text.Spanned ? ((android.text.Spanned) text)
            .getSpans(0, text.length(), android.text.style.ClickableSpan.class).length : 0;
        return new String[] {String.valueOf(text), Boolean.toString(info.isPassword()),
            info.getTextSelectionStart() + " to " + info.getTextSelectionEnd(),
            String.valueOf(info.getHintText()), Boolean.toString(info.isShowingHintText()),
            Integer.toString(links), String.valueOf(info.getContentDescription()),
            info.toString()};
    }

    /** Has {@code view} draw its text in capitals, as the theme of some devices has a button do. */
    static void capitals(View view) {
        ((TextView) view).setAllCaps(true);
    }

    /** Lets go of the nodes {@link #told} made. */
    static void forgetNodes() {
        NODES.clear();
    }

    /** Gives the field in {@code view} a hint. */
    static void hint(View view) {
        field(view).setHint("A hint");
    }

    /** How often the link that {@link #link} made was pressed. */
    private static volatile int pressed;

    static int pressed() {
        return pressed;
    }

    /** Makes the text of the field in {@code view} a link, as pasted text may have one. */
    static void link(View view) {
        pressed = 0;
        android.text.Editable text = field(view).getText();
        text.setSpan(new android.text.style.ClickableSpan() {
            @Override
            public void onClick(View clicked) {
                pressed++;
            }
        }, 0, text.length(), android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
    }

    /** Ends the process that draws the page {@code view}, as Android does for its memory, or in a crash. */
    static void endPage(View view, boolean crash) {
        ((android.webkit.WebView) ((android.view.ViewGroup) view).getChildAt(0))
            .loadUrl(crash ? "chrome://crash" : "chrome://kill");
    }

    /** See {@link RnTestActivity#refusing}. */
    static void refuse(android.app.Activity activity, boolean refusing) {
        ((RnTestActivity) activity).refusing = refusing;
    }

    /** See {@link RnTestActivity#onDisplay}. */
    static void onDisplay(android.app.Activity activity, float times) {
        ((RnTestActivity) activity).onDisplay(times);
    }

    /** What the system's picker answers with once {@code uri} is chosen. */
    static android.content.Intent chosen(String uri) {
        return new android.content.Intent().setData(Uri.parse(uri));
    }

    /** How long job {@code id} may wait for its constraints (0: for ever). */
    static long jobDelay(int id) {
        android.app.job.JobInfo job = RnServices.context()
            .getSystemService(android.app.job.JobScheduler.class).getPendingJob(id);
        if (job == null) {
            throw new IllegalStateException("Android has no job " + id + ": it ended, or never was");
        }
        return job.getMaxExecutionDelayMillis();
    }

    /**
     * How many bytes Android 8.0's {@code ExifInterface} is given of a
     * picture of {@code length} bytes. It asks in this way, and goes on only
     * when it is given all 5000.
     */
    static int exifGiven(int length) throws java.io.IOException {
        byte[] asked = new byte[5000];
        return new java.io.BufferedInputStream(RnServices.exif(new byte[length]), asked.length)
            .read(asked);
    }

    /** Whether two taps, each a surface and an action, share a pending intent. */
    static boolean sharePending(String surface, String action, String other, String otherAction) {
        return RnSurfaceActivity.pending(RnServices.context(), surface, action)
            .equals(RnSurfaceActivity.pending(RnServices.context(), other, otherAction));
    }

    /** Writes the suite's document in another process, and says whether that one died of it. */
    static boolean writerDies() {
        Uri writer = Uri.parse("content://" + RnServices.packageName() + ".rn.writer");
        // Unstable: a provider that dies would take this process along.
        try (android.content.ContentProviderClient client = RnServices.context()
                 .getContentResolver().acquireUnstableContentProviderClient(writer)) {
            client.call("write", null, null);
            return false;
        } catch (android.os.RemoteException died) {
            return true;
        }
    }

    /** The notifications shown on {@code channel}, oldest first: title, body, title, … */
    static String[] notifications(String channel) {
        android.app.NotificationManager manager =
            RnServices.context().getSystemService(android.app.NotificationManager.class);
        List<android.service.notification.StatusBarNotification> shown = new ArrayList<>();
        for (android.service.notification.StatusBarNotification one : manager.getActiveNotifications()) {
            if (channel.equals(one.getNotification().getChannelId())) {
                shown.add(one);
            }
        }
        shown.sort((a, b) -> Integer.compare(a.getId(), b.getId()));
        List<String> said = new ArrayList<>();
        for (android.service.notification.StatusBarNotification one : shown) {
            android.os.Bundle extras = one.getNotification().extras;
            said.add(String.valueOf(extras.getCharSequence(android.app.Notification.EXTRA_TITLE)));
            said.add(String.valueOf(extras.getCharSequence(android.app.Notification.EXTRA_TEXT)));
        }
        return said.toArray(new String[0]);
    }

    /** Deletes {@code channel}, and with it the notifications on it. */
    static void deleteChannel(String channel) {
        RnServices.context().getSystemService(android.app.NotificationManager.class)
            .deleteNotificationChannel(channel);
    }

    /**
     * A new document that the system's media provider keeps for this
     * application, or null before Android 10. It stays pending, so no other
     * application is shown it.
     */
    static String newDocument() {
        if (Build.VERSION.SDK_INT < 29) {
            return null;
        }
        android.content.ContentValues values = new android.content.ContentValues();
        values.put(android.provider.MediaStore.MediaColumns.DISPLAY_NAME, "rustnative-suite.txt");
        values.put(android.provider.MediaStore.MediaColumns.MIME_TYPE, "text/plain");
        values.put(android.provider.MediaStore.MediaColumns.IS_PENDING, 1);
        return RnServices.context().getContentResolver()
            .insert(android.provider.MediaStore.Downloads.EXTERNAL_CONTENT_URI, values).toString();
    }

    /** Deletes what {@link #newDocument} made. */
    static void deleteDocument(String uri) {
        RnServices.context().getContentResolver().delete(android.net.Uri.parse(uri), null, null);
    }

    /**
     * Has the runtime write its reference tables to the log, between two
     * lines that say {@code mark}, while {@code handed} is handed over.
     */
    static void references(String mark, String[] handed) throws ReflectiveOperationException {
        android.util.Log.i("RnProbe", mark);
        android.os.Debug.class.getMethod("dumpReferenceTables").invoke(null);
        android.util.Log.i("RnProbe", mark);
    }

    /**
     * The view's style: background colour (ARGB, 0 when the background is
     * not the framework's), text colour, text size (px), font weight, corner
     * radius (px), elevation (px), alpha, layout direction (1 right to left),
     * visibility (1 visible), enabled (1), left padding (px), right padding
     * (px).
     */
    static float[] style(View view) {
        float background = 0;
        float radius = 0;
        GradientDrawable box = box(view.getBackground());
        if (box != null) {
            if (box.getColor() != null) {
                background = Float.intBitsToFloat(box.getColor().getDefaultColor());
            }
            radius = box.getCornerRadius();
        }
        float text = 0;
        float size = 0;
        float weight = 0;
        if (view instanceof TextView) {
            TextView textView = (TextView) view;
            text = Float.intBitsToFloat(textView.getCurrentTextColor());
            size = textView.getTextSize();
            android.graphics.Typeface face = textView.getTypeface();
            if (face != null) {
                // Before Android 9 a typeface tells only whether it is bold.
                weight = Build.VERSION.SDK_INT >= 28 ? face.getWeight() : face.isBold() ? 700 : 400;
            }
        }
        return new float[] {
            background, text, size, weight, radius, view.getElevation(), view.getAlpha(),
            view.getLayoutDirection() == View.LAYOUT_DIRECTION_RTL ? 1 : 0,
            view.getVisibility() == View.VISIBLE ? 1 : 0,
            view.isEnabled() ? 1 : 0,
            view.getPaddingLeft(), view.getPaddingRight(),
        };
    }

    private static GradientDrawable box(Drawable drawable) {
        if (drawable instanceof RippleDrawable && ((RippleDrawable) drawable).getNumberOfLayers() > 0) {
            drawable = ((RippleDrawable) drawable).getDrawable(0);
        }
        if (drawable instanceof StateListDrawable) {
            drawable = drawable.getCurrent();
        }
        return drawable instanceof GradientDrawable ? (GradientDrawable) drawable : null;
    }

    /** The class of the view's background drawable (null for none). */
    static String backgroundClass(View view) {
        Drawable background = view.getBackground();
        return background == null ? null : background.getClass().getName();
    }

    /** The view's identity (to tell the same view from a replacement). */
    static int identity(View view) {
        return System.identityHashCode(view);
    }

    /** Hands {@code activity} a press of a key, as its window does. */
    static boolean key(RnActivity activity, int code, int meta) {
        return activity.dispatchKeyEvent(new android.view.KeyEvent(0, 0,
            android.view.KeyEvent.ACTION_DOWN, code, 0, meta));
    }

    /** Hands {@code activity} a key going down (0) or up (1), pressed or repeated. */
    static boolean key(RnActivity activity, int action, int code, int repeat, int meta) {
        return activity.dispatchKeyEvent(
            new android.view.KeyEvent(0, 0, action, code, repeat, meta));
    }

    /**
     * Pastes {@code text} into {@code field} as its own Paste does. From
     * Android 12 on, what a paste hands the field can be handed to it
     * directly, and the person's clipboard is neither read nor written;
     * before, the text goes through the clipboard, which is put back.
     */
    static boolean paste(TextView field, String text) {
        android.content.ClipData clip = android.content.ClipData.newPlainText("conformance", text);
        if (Build.VERSION.SDK_INT >= 31) {
            return field.performReceiveContent(new android.view.ContentInfo.Builder(
                clip, android.view.ContentInfo.SOURCE_CLIPBOARD).build()) == null;
        }
        android.content.ClipboardManager clipboard = (android.content.ClipboardManager)
            field.getContext().getSystemService(android.content.Context.CLIPBOARD_SERVICE);
        android.content.ClipData had = clipboard.getPrimaryClip();
        clipboard.setPrimaryClip(clip);
        try {
            return field.onTextContextMenuItem(android.R.id.paste);
        } finally {
            if (had != null) {
                clipboard.setPrimaryClip(had);
            } else if (Build.VERSION.SDK_INT >= 28) {
                clipboard.clearPrimaryClip();
            }
        }
    }

    /**
     * Hands {@code activity} one event of a mouse at ({@code dx}, {@code dy})
     * pixels from the middle of {@code view}, as its window does.
     */
    static boolean mouse(RnActivity activity, View view, float dx, float dy, int action,
        int buttons, long down, long at) {
        int[] corner = new int[2];
        view.getLocationInWindow(corner);
        MotionEvent.PointerProperties pointer = new MotionEvent.PointerProperties();
        pointer.id = 0;
        pointer.toolType = MotionEvent.TOOL_TYPE_MOUSE;
        MotionEvent.PointerCoords coords = new MotionEvent.PointerCoords();
        coords.x = corner[0] + view.getWidth() / 2f + dx;
        coords.y = corner[1] + view.getHeight() / 2f + dy;
        coords.pressure = buttons == 0 ? 0 : 1;
        coords.size = 1;
        MotionEvent event = MotionEvent.obtain(down, at, action, 1,
            new MotionEvent.PointerProperties[] {pointer},
            new MotionEvent.PointerCoords[] {coords}, 0, buttons, 1, 1, 0, 0,
            InputDevice.SOURCE_MOUSE, 0);
        try {
            switch (action) {
                case MotionEvent.ACTION_DOWN:
                case MotionEvent.ACTION_MOVE:
                case MotionEvent.ACTION_UP:
                    return activity.dispatchTouchEvent(event);
                default:
                    return activity.dispatchGenericMotionEvent(event);
            }
        } finally {
            event.recycle();
        }
    }

    /**
     * Hands {@code view} itself one event of a finger at ({@code x},
     * {@code y}) pixels from its corner; whether it takes it.
     */
    static boolean touch(View view, float x, float y, int action, long down, long at) {
        MotionEvent event = MotionEvent.obtain(down, at, action, x, y, 0);
        try {
            return view.onTouchEvent(event);
        } finally {
            event.recycle();
        }
    }

    /** When the finger of {@link #finger(View, int, float, float)} went down. */
    private static long wentDown;

    /**
     * Hands the window of {@code root} one event of a finger at ({@code x},
     * {@code y}) in it, as Android does.
     */
    static void finger(View root, int action, float x, float y) {
        long now = android.os.SystemClock.uptimeMillis();
        if (action == MotionEvent.ACTION_DOWN) {
            wentDown = now;
        }
        MotionEvent event = MotionEvent.obtain(wentDown, now, action, x, y, 0);
        event.setSource(InputDevice.SOURCE_TOUCHSCREEN);
        root.getRootView().dispatchTouchEvent(event);
        event.recycle();
    }

    /** Where in its window {@code view} is, at the share {@code across} of its width. */
    static float[] place(View view, float across) {
        int[] corner = new int[2];
        view.getLocationInWindow(corner);
        return new float[] {
            corner[0] + view.getWidth() * across, corner[1] + view.getHeight() / 2f};
    }

    /** Whether {@code view}, or anything in it, is drawn as pressed. */
    static boolean looksPressed(View view) {
        if (view.isPressed()) {
            return true;
        }
        if (view instanceof android.view.ViewGroup) {
            android.view.ViewGroup group = (android.view.ViewGroup) view;
            for (int i = 0; i < group.getChildCount(); i++) {
                if (looksPressed(group.getChildAt(i))) {
                    return true;
                }
            }
        }
        return false;
    }

    /** Invokes back as the system does; false when it would do its own. */
    @SuppressWarnings("deprecation")
    static boolean back(RnActivity activity) {
        if (Build.VERSION.SDK_INT < 33) {
            activity.onBackPressed();
            return true;
        }
        if (activity.backCallback == null) {
            return false;
        }
        ((android.window.OnBackInvokedCallback) activity.backCallback).onBackInvoked();
        return true;
    }

    /** A view that is watched. A class of its own, to be found in a dump. */
    private static final class Watched extends WeakReference<View> {
        Watched(View view) {
            super(view);
        }
    }

    private static final List<Watched> SEEN = new ArrayList<>();

    /** Watches {@code view} and everything in it ({@link #leaked}). */
    static void watch(View view) {
        SEEN.add(new Watched(view));
        if (view instanceof android.view.ViewGroup) {
            android.view.ViewGroup group = (android.view.ViewGroup) view;
            for (int i = 0; i < group.getChildCount(); i++) {
                watch(group.getChildAt(i));
            }
        }
    }

    /** How many views are watched. */
    static int watched() {
        return SEEN.size();
    }

    /** How many children {@code view} has. */
    static int children(View view) {
        return ((android.view.ViewGroup) view).getChildCount();
    }

    /**
     * What a listener of the field {@code view} hears was in it, once it is
     * no longer masked, as it is unmasked to show {@code text}.
     */
    static String heardUnmasked(View view, final String text) {
        final android.widget.EditText edit = (android.widget.EditText) view;
        final StringBuilder heard = new StringBuilder();
        android.text.TextWatcher listener = new android.text.TextWatcher() {
            private void hear(CharSequence held) {
                // Unmasked, a single line has a method of its own.
                if (!(edit.getTransformationMethod()
                        instanceof android.text.method.PasswordTransformationMethod)) {
                    heard.append(held).append('\n');
                }
            }

            @Override
            public void beforeTextChanged(CharSequence held, int start, int count, int after) {
                hear(held);
            }

            @Override
            public void onTextChanged(CharSequence held, int start, int before, int count) {
                hear(held);
            }

            @Override
            public void afterTextChanged(android.text.Editable held) {
                hear(held);
            }
        };
        edit.addTextChangedListener(listener);
        RnViews.setSecret(view, false, text);
        edit.removeTextChangedListener(listener);
        return heard.toString();
    }

    /** Where {@link #composing} composes, as an input method keeps it. */
    private static android.view.inputmethod.InputConnection composer;

    /**
     * Composes {@code text} in the field {@code view}, as an input method
     * in the middle of a word does, unless it is empty; what is being
     * composed there now.
     */
    static String composing(View view, String text) {
        android.widget.EditText edit = (android.widget.EditText) view;
        if (!text.isEmpty()) {
            if (android.view.inputmethod.BaseInputConnection.getComposingSpanStart(edit.getText()) < 0) {
                composer = edit.onCreateInputConnection(new android.view.inputmethod.EditorInfo());
            }
            composer.setComposingText(text, 1);
        }
        android.text.Editable held = edit.getText();
        int start = android.view.inputmethod.BaseInputConnection.getComposingSpanStart(held);
        int end = android.view.inputmethod.BaseInputConnection.getComposingSpanEnd(held);
        return start < 0 ? "" : held.subSequence(start, end).toString();
    }

    /** The field in {@code view}: itself, or a stepper's number. */
    static android.widget.EditText field(View view) {
        return (android.widget.EditText)
            (view instanceof android.widget.EditText ? view : ((android.view.ViewGroup) view).getChildAt(1));
    }

    /** Selects all the field in {@code view} holds, as its menu does. */
    static void selectAll(View view) {
        android.widget.EditText edit = field(view);
        if (edit.getTransformationMethod()
                instanceof android.text.method.PasswordTransformationMethod) {
            // The menu of a masked one has no such item.
            edit.selectAll();
        } else {
            edit.onTextContextMenuItem(android.R.id.selectAll);
        }
    }

    /** Clicks the child {@code index} of {@code view}. */
    static void press(View view, int index) {
        ((android.view.ViewGroup) view).getChildAt(index).performClick();
    }

    /** The connection {@link #enter} last opened to type through. */
    private static android.view.inputmethod.InputConnection opened;

    /**
     * Enters {@code text} in the field in {@code view} in one of the ways a
     * person, a keyboard, a screen reader or a password manager does. What a
     * paste brings is handed over as Android hands it over, and the
     * clipboard is neither read nor written.
     */
    static void enter(View view, String way, String text) {
        android.widget.EditText edit = field(view);
        switch (way) {
            case "commit":
                opened = edit.onCreateInputConnection(new android.view.inputmethod.EditorInfo());
                if (opened != null) {
                    opened.commitText(text, 1);
                }
                break;
            case "compose":
                opened = edit.onCreateInputConnection(new android.view.inputmethod.EditorInfo());
                if (opened != null) {
                    opened.setComposingText(text, 1);
                }
                break;
            case "commit on":
                // Through the connection a keyboard still holds.
                opened.commitText(text, 1);
                opened.deleteSurroundingText(1, 0);
                opened.finishComposingText();
                break;
            case "paste":
                if (Build.VERSION.SDK_INT >= 31) {
                    edit.performReceiveContent(new android.view.ContentInfo.Builder(
                        android.content.ClipData.newPlainText("", text),
                        android.view.ContentInfo.SOURCE_CLIPBOARD).build());
                }
                break;
            case "autofill":
                if (Build.VERSION.SDK_INT >= 26) {
                    edit.autofill(android.view.autofill.AutofillValue.forText(text));
                }
                break;
            case "screen reader":
                android.os.Bundle said = new android.os.Bundle();
                said.putCharSequence(android.view.accessibility.AccessibilityNodeInfo
                    .ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text);
                int set = android.view.accessibility.AccessibilityNodeInfo.ACTION_SET_TEXT;
                view.performAccessibilityAction(set, said);
                edit.performAccessibilityAction(set, said);
                break;
            case "undo":
                edit.onTextContextMenuItem(android.R.id.undo);
                break;
            default:
                throw new IllegalArgumentException(way);
        }
    }

    /** Thrown to leave a loop of {@link #turn}. */
    private static final class Turned extends RuntimeException {}

    /**
     * Lets the main looper run for {@code millis}: a tap, a list's choice
     * and a dialog's button are each posted. The suites keep the main
     * thread, so its loop runs here, until a message of our own leaves it.
     */
    static void turn(long millis) {
        new android.os.Handler(android.os.Looper.getMainLooper()).postDelayed(() -> {
            throw new Turned();
        }, millis);
        try {
            android.os.Looper.loop();
        } catch (Turned turned) {
            // It ran.
        }
    }

    /** Hands {@code activity} a key pressed and released, as its window does. */
    private static void keyPress(RnActivity activity, int code) {
        long now = android.os.SystemClock.uptimeMillis();
        for (int action : new int[] {0, 1}) {
            activity.dispatchKeyEvent(new android.view.KeyEvent(now, now, action, code, 0));
        }
    }

    /**
     * Hands {@code activity} a finger that goes down on {@code view} at the
     * share {@code from} of its width and up at {@code to}, as its window
     * does.
     */
    private static void finger(RnActivity activity, View view, float from, float to) {
        int[] corner = new int[2];
        view.getLocationInWindow(corner);
        long down = android.os.SystemClock.uptimeMillis();
        for (int step = 0; step <= 5; step++) {
            int action = step == 0 ? MotionEvent.ACTION_DOWN
                : step == 5 ? MotionEvent.ACTION_UP : MotionEvent.ACTION_MOVE;
            if (action == MotionEvent.ACTION_MOVE && from == to) {
                continue;
            }
            float share = from + (to - from) * Math.min(step, 4) / 4;
            MotionEvent event = MotionEvent.obtain(down, down + step * 20L, action,
                corner[0] + view.getWidth() * share, corner[1] + view.getHeight() / 2f, 0);
            event.setSource(InputDevice.SOURCE_TOUCHSCREEN);
            activity.dispatchTouchEvent(event);
            event.recycle();
        }
        // A list tells of a tap only once it was seen pressed.
        turn(150);
    }

    /**
     * Takes the focus from {@code view} and gives it to none. Before Android 9
     * {@code clearFocus} gives it to the first view that takes it, which may
     * be the same one.
     */
    static void leaveNothingFocused(View view) {
        android.view.ViewGroup root = (android.view.ViewGroup) view.getRootView();
        int before = root.getDescendantFocusability();
        root.setDescendantFocusability(android.view.ViewGroup.FOCUS_BLOCK_DESCENDANTS);
        view.clearFocus();
        root.setDescendantFocusability(before);
    }

    /**
     * The content of each window of this process. Before Android 10 only a
     * class that is not public tells.
     */
    private static List<View> windows() {
        if (Build.VERSION.SDK_INT >= 29) {
            return android.view.inspector.WindowInspector.getGlobalWindowViews();
        }
        try {
            Class<?> global = Class.forName("android.view.WindowManagerGlobal");
            Object all = global.getMethod("getInstance").invoke(null);
            List<View> views = new ArrayList<>();
            for (String name : (String[]) global.getMethod("getViewRootNames").invoke(all)) {
                views.add((View) global.getMethod("getRootView", String.class).invoke(all, name));
            }
            return views;
        } catch (ReflectiveOperationException e) {
            throw new AssertionError(e);
        }
    }

    /** What is on the screen above {@code activity}'s own window: a dialog, or a list to choose from. */
    private static List<View> open(RnActivity activity) {
        List<View> above = new ArrayList<>(windows());
        above.remove(activity.getWindow().getDecorView());
        return above;
    }

    /** How many windows {@link #open} finds. */
    static int above(RnActivity activity) {
        return open(activity).size();
    }

    private static <T extends View> T inside(View view, Class<T> kind) {
        if (kind.isInstance(view)) {
            return kind.cast(view);
        }
        if (view instanceof android.view.ViewGroup) {
            android.view.ViewGroup group = (android.view.ViewGroup) view;
            for (int i = 0; i < group.getChildCount(); i++) {
                T found = inside(group.getChildAt(i), kind);
                if (found != null) {
                    return found;
                }
            }
        }
        return null;
    }

    /**
     * Chooses another item, or another day, than {@code view} shows in what is
     * open above {@code activity}, if anything is.
     */
    static void choose(RnActivity activity, View view) {
        for (View root : open(activity)) {
            android.widget.DatePicker day = inside(root, android.widget.DatePicker.class);
            android.widget.ListView list = inside(root, android.widget.ListView.class);
            if (day != null) {
                int now = day.getDayOfMonth();
                day.updateDate(day.getYear(), day.getMonth(), now > 1 ? now - 1 : 2);
                root.findViewById(android.R.id.button1).performClick();
            } else if (list != null) {
                pick(list, ((android.widget.Spinner) view).getSelectedItemPosition() == 0 ? 1 : 0);
            }
        }
        turn(100);
    }

    /** Taps the item {@code at} of the list that is open above {@code activity}. */
    static void pick(RnActivity activity, int at) {
        for (View root : open(activity)) {
            android.widget.ListView list = inside(root, android.widget.ListView.class);
            if (list != null) {
                pick(list, at);
            }
        }
        turn(100);
    }

    private static void pick(android.widget.ListView list, int at) {
        list.performItemClick(list.getChildAt(at), at, list.getItemIdAtPosition(at));
    }

    /** What the select {@code view} draws while its list is closed. */
    static String drawn(View view) {
        View item = ((android.widget.Spinner) view).getSelectedView();
        return item == null ? "" : ((TextView) item).getText().toString();
    }

    /** The row of item {@code at} of {@code list}, which is scrolled there if it is not in sight. */
    private static View item(android.widget.ListView list, int at) {
        View row = list.getChildAt(at - list.getFirstVisiblePosition());
        if (row == null || row.getTop() < 0 || row.getBottom() > list.getHeight()) {
            list.setSelection(at);
            turn(100);
            row = list.getChildAt(at - list.getFirstVisiblePosition());
        }
        return row;
    }

    /**
     * Does by {@code means} what changes the value of {@code view}, as a
     * person does it, and lets the looper bring what comes of it. False if
     * {@code means} changes no control of its kind.
     */
    static boolean change(RnActivity activity, View view, String means) {
        // A person acts on what is drawn.
        turn(50);
        boolean text = view instanceof android.widget.EditText;
        if (text || view instanceof RnStepper) {
            android.widget.EditText edit = field(view);
            String had = edit.getText().toString();
            String typed = text ? "c" : "7".equals(had) ? "8" : "7";
            if (means.equals("Pointer")) {
                if (text) {
                    return false;
                }
                View down = ((android.view.ViewGroup) view).getChildAt(0);
                finger(activity, down.isEnabled() || had.compareTo("0") != 0 ? down
                    : ((android.view.ViewGroup) view).getChildAt(2), 0.5f, 0.5f);
                return true;
            }
            edit.requestFocus();
            if (text) {
                edit.setSelection(edit.length());
            } else {
                edit.selectAll();
            }
            switch (means) {
                case "Keyboard":
                    keyPress(activity, text ? android.view.KeyEvent.KEYCODE_C
                        : android.view.KeyEvent.KEYCODE_0 + typed.charAt(0) - '0');
                    break;
                case "Paste":
                    paste(edit, typed);
                    break;
                case "InputMethod":
                    enter(view, "commit", typed);
                    break;
                default:
                    enter(view, "screen reader", text ? had + typed : typed);
                    break;
            }
            return true;
        }
        if (means.equals("Paste") || means.equals("InputMethod")) {
            return false;
        }
        boolean keys = means.equals("Keyboard");
        boolean pointer = means.equals("Pointer");
        int click = android.view.accessibility.AccessibilityNodeInfo.ACTION_CLICK;
        if (keys && !view.requestFocus()) {
            throw new IllegalStateException(view + " takes no focus");
        }
        if (view instanceof android.widget.SeekBar) {
            android.widget.SeekBar bar = (android.widget.SeekBar) view;
            boolean least = bar.getProgress() == bar.getMin();
            if (keys) {
                keyPress(activity, least ? android.view.KeyEvent.KEYCODE_DPAD_RIGHT
                    : android.view.KeyEvent.KEYCODE_DPAD_LEFT);
            } else if (pointer) {
                float at = bar.getProgress() * 2 < bar.getMax() ? 0.75f : 0.25f;
                finger(activity, bar, at, at);
            } else {
                bar.performAccessibilityAction(least
                    ? android.view.accessibility.AccessibilityNodeInfo.ACTION_SCROLL_FORWARD
                    : android.view.accessibility.AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD,
                    null);
            }
        } else if (view instanceof android.widget.ListView) {
            android.widget.ListView list = (android.widget.ListView) view;
            int at = list.getCheckedItemPosition() == 0 ? 1 : 0;
            if (keys) {
                for (int step = 0; step < 3 && list.getSelectedItemPosition() != at; step++) {
                    keyPress(activity, list.getSelectedItemPosition() < at
                        ? android.view.KeyEvent.KEYCODE_DPAD_DOWN
                        : android.view.KeyEvent.KEYCODE_DPAD_UP);
                }
                keyPress(activity, android.view.KeyEvent.KEYCODE_ENTER);
            } else if (pointer) {
                finger(activity, item(list, at), 0.5f, 0.5f);
            } else {
                item(list, at).performAccessibilityAction(click, null);
            }
        } else {
            if (keys) {
                keyPress(activity, android.view.KeyEvent.KEYCODE_SPACE);
            } else if (pointer) {
                finger(activity, view, 0.5f, 0.5f);
            } else {
                view.performAccessibilityAction(click, null);
            }
            turn(50);
            choose(activity, view);
        }
        turn(50);
        return true;
    }

    /** Drags the thumb of the toggle {@code view} to its other side. */
    static void dragThumb(RnActivity activity, View view) {
        android.widget.Switch toggle = (android.widget.Switch) view;
        android.graphics.Rect thumb = toggle.getThumbDrawable().getBounds();
        float width = view.getWidth();
        int by = toggle.isChecked() ? -2 : 2;
        finger(activity, view, thumb.exactCenterX() / width,
            (thumb.exactCenterX() + by * thumb.width()) / width);
    }

    /** What {@code view} shows as its value. */
    static String shown(View view) {
        if (view instanceof android.widget.CompoundButton) {
            return Boolean.toString(((android.widget.CompoundButton) view).isChecked());
        }
        if (view instanceof android.widget.SeekBar) {
            // Where the thumb stands as well.
            return ((android.widget.SeekBar) view).getProgress() + " at "
                + ((android.widget.SeekBar) view).getThumb().getBounds().left;
        }
        if (view instanceof android.widget.Spinner) {
            return String.valueOf(((android.widget.Spinner) view).getSelectedItem());
        }
        if (view instanceof android.widget.ListView) {
            return Integer.toString(((android.widget.ListView) view).getCheckedItemPosition());
        }
        return (view instanceof RnStepper ? field(view) : (TextView) view).getText().toString();
    }

    /** Which of "click" and "select" a screen reader is offered for {@code view}. */
    static String offered(View view) {
        List<android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction> offered =
            view.createAccessibilityNodeInfo().getActionList();
        List<String> said = new java.util.ArrayList<>();
        if (offered.contains(
            android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK)) {
            said.add("click");
        }
        if (offered.contains(
            android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction.ACTION_SELECT)) {
            said.add("select");
        }
        return String.join(" ", said);
    }

    /** Selects {@code view} as a screen reader does; whether it took that. */
    static boolean select(View view) {
        return view.performAccessibilityAction(
            android.view.accessibility.AccessibilityNodeInfo.ACTION_SELECT, null);
    }

    /** All the field {@code view} holds, once it is selected and the field offers to copy it. */
    static String copied(View view) {
        android.widget.EditText edit = field(view);
        edit.requestFocus();
        selectAll(view);
        boolean offered = edit.createAccessibilityNodeInfo().getActionList().contains(
            android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction.ACTION_COPY);
        return !offered ? "" : edit.getText().subSequence(
            edit.getSelectionStart(), edit.getSelectionEnd()).toString();
    }

    /**
     * Whether a screen reader is told that {@code view} is only read. Android
     * has no word for that: it is in use, can have the focus, and offers
     * nothing that changes it.
     */
    static boolean toldReadOnly(View view) {
        return view.createAccessibilityNodeInfo().isEnabled() && view.hasFocusable()
            && !offersChange(view);
    }

    private static boolean offersChange(View view) {
        if (view instanceof RnStepper || view instanceof android.widget.ListView) {
            android.view.ViewGroup group = (android.view.ViewGroup) view;
            for (int i = 0; i < group.getChildCount(); i++) {
                if (offersChange(group.getChildAt(i))) {
                    return true;
                }
            }
            return false;
        }
        android.view.accessibility.AccessibilityNodeInfo info = view.createAccessibilityNodeInfo();
        List<android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction> offered =
            info.getActionList();
        if (view instanceof android.widget.EditText) {
            return info.isEditable() || offered.contains(android.view.accessibility
                .AccessibilityNodeInfo.AccessibilityAction.ACTION_SET_TEXT);
        }
        if (view instanceof android.widget.SeekBar) {
            return offered.contains(android.view.accessibility.AccessibilityNodeInfo
                    .AccessibilityAction.ACTION_SET_PROGRESS)
                || offered.contains(android.view.accessibility.AccessibilityNodeInfo
                    .AccessibilityAction.ACTION_SCROLL_FORWARD)
                || offered.contains(android.view.accessibility.AccessibilityNodeInfo
                    .AccessibilityAction.ACTION_SCROLL_BACKWARD);
        }
        return info.isEnabled() && (info.isClickable() || offered.contains(android.view
            .accessibility.AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK));
    }

    /**
     * What the field in {@code view} holds, how much of it is selected, what
     * is being composed in it, whether a keyboard is shown for it, its input
     * type, and whether it shows dots.
     */
    static String[] entered(View view) {
        android.text.Editable held = field(view).getText();
        int start = android.view.inputmethod.BaseInputConnection.getComposingSpanStart(held);
        int end = android.view.inputmethod.BaseInputConnection.getComposingSpanEnd(held);
        android.widget.EditText edit = field(view);
        return new String[] {held.toString(),
            Integer.toString(Math.abs(edit.getSelectionEnd() - edit.getSelectionStart())),
            start < 0 ? "" : held.subSequence(start, end).toString(),
            Boolean.toString(edit.onCheckIsTextEditor()), Integer.toString(edit.getInputType()),
            Boolean.toString(edit.getTransformationMethod()
                instanceof android.text.method.PasswordTransformationMethod)};
    }

    /**
     * Which of the views watched something still holds, and what is known of
     * each: all were taken out of the tree, so one in a window yet is as much
     * left behind as one out of it. Forgets them, unless one is held yet:
     * then {@link #dump} says who holds it.
     */
    static String leaked() {
        // A weak reference may outlive one collection, and a view a few of
        // them (Android 17 took 1.5 s to let the last one go).
        String held = "";
        for (int attempt = 0; attempt < 200; attempt++) {
            Runtime.getRuntime().gc();
            System.runFinalization();
            held = held();
            if (held.isEmpty()) {
                break;
            }
            android.os.SystemClock.sleep(50);
        }
        if (held.isEmpty()) {
            SEEN.clear();
        }
        return held;
    }

    /** Writes the whole heap to a file, and forgets the views watched. Where the file is. */
    static String dump() throws java.io.IOException {
        java.io.File file = new java.io.File(RnServices.context().getCacheDir(), "held.hprof");
        android.os.Debug.dumpHprofData(file.getPath());
        SEEN.clear();
        return file.getPath();
    }

    /** What {@link #hold} holds. */
    private static View[] kept;
    private static java.lang.ref.SoftReference<View> softly;

    /** Holds two views that are watched, one of them softly, or lets them go. */
    static void hold(boolean held) {
        kept = held ? new View[] {null, new View(RnServices.context())} : null;
        softly = held ? new java.lang.ref.SoftReference<>(new View(RnServices.context())) : null;
        if (held) {
            watch(kept[1]);
            watch(softly.get());
        }
    }

    /** Holds a view as a container's list of its children does. */
    static final class Ordered {
        private final ArrayList<View> views = new ArrayList<>();
    }

    /** Holds a view further from its root than a list does. */
    private static Object[] deep;

    /** A list with a watched view in it, which something else holds {@code also}. */
    static Ordered ordered(boolean also) {
        Ordered list = new Ordered();
        View view = new View(RnServices.context());
        list.views.add(view);
        watch(view);
        deep = also ? new Object[] {new Object[] {new Object[] {new Object[] {
            new Object[] {view}}}}} : null;
        return list;
    }

    /**
     * The watched views that are still there. A method of its own, as its
     * frame goes with the views in it before the next collection.
     */
    private static String held() {
        StringBuilder said = new StringBuilder();
        for (int i = 0; i < SEEN.size(); i++) {
            View view = SEEN.get(i).get();
            if (view != null) {
                said.append(i).append(" of ").append(SEEN.size()).append(": ").append(about(view))
                    .append('\n');
            }
        }
        return said.toString();
    }

    /** What may tell who holds {@code view}. */
    private static String about(View view) {
        String said = view.getClass().getName() + (view.isAttachedToWindow() ? ", attached" : "")
            + (view.isFocused() ? ", focused" : "");
        // The input method manager keeps the view it serves, and the next one.
        Object manager = view.getContext().getSystemService(
            android.content.Context.INPUT_METHOD_SERVICE);
        for (String name : new String[] {"mServedView", "mNextServedView"}) {
            said += inside(manager, name) == view ? ", " + name : "";
        }
        // A window keeps the view whose change it has yet to tell of.
        if (view.getContext() instanceof android.app.Activity) {
            Object root = ((android.app.Activity) view.getContext()).getWindow().getDecorView()
                .getParent();
            Object change = inside(root, "mSendWindowContentChangedAccessibilityEvent");
            said += inside(change, "mSource") == view ? ", mSource" : "";
        }
        return said;
    }

    /** What the field {@code name} of {@code object} holds; null too where Android does not say. */
    private static Object inside(Object object, String name) {
        if (object == null) {
            return null;
        }
        try {
            java.lang.reflect.Field field = object.getClass().getDeclaredField(name);
            field.setAccessible(true);
            return field.get(object);
        } catch (ReflectiveOperationException | RuntimeException kept) {
            return null;
        }
    }

    /** {@link RnTlsServer#start}. */
    static int tlsServer(int key, byte[] certificate) throws Exception {
        return RnTlsServer.start(key, certificate);
    }

    /** {@link RnTlsServer#publicKey}. */
    static byte[] tlsKey(int key) throws Exception {
        return RnTlsServer.publicKey(key);
    }

    /** {@link RnTlsServer#sign}. */
    static byte[] tlsSign(int key, byte[] bytes) throws Exception {
        return RnTlsServer.sign(key, bytes);
    }

    static byte[] sha256(byte[] bytes) throws Exception {
        return java.security.MessageDigest.getInstance("SHA-256").digest(bytes);
    }

    /** {@link RnTlsServer#received}. */
    static String tlsReceived() {
        return RnTlsServer.received();
    }

    private static android.content.Context known;

    /**
     * Whether the services stand in an application that Android has no
     * package of, so that every question about it fails.
     */
    static void unknownPackage(boolean on) throws Exception {
        java.lang.reflect.Field context = RnServices.class.getDeclaredField("context");
        context.setAccessible(true);
        if (known == null) {
            known = RnServices.context();
        }
        context.set(null, !on ? known : new android.content.ContextWrapper(known) {
            @Override
            public String getPackageName() {
                return "dev.rustnative.installed.by.nobody";
            }
        });
    }

    /** {@link RnLostKeystore#stand}. */
    static void keystore(int in) throws Exception {
        RnLostKeystore.stand(in);
    }

    /** The view of a node, and the parts of it that Android gives the focus themselves. */
    private static List<View> parts(View view) {
        List<View> parts = new java.util.ArrayList<>();
        parts.add(view);
        if (view instanceof RnTabs || view instanceof RnStepper) {
            for (int i = 0; i < ((android.view.ViewGroup) view).getChildCount(); i++) {
                parts.add(((android.view.ViewGroup) view).getChildAt(i));
            }
        }
        return parts;
    }

    /** How each part of {@code view} takes the focus: by a tap too, by keys, or not. */
    static String focusable(View view) {
        StringBuilder said = new StringBuilder();
        for (View part : parts(view)) {
            said.append(part.isFocusableInTouchMode() ? 't' : part.isFocusable() ? 'k' : '-');
        }
        return said.toString();
    }

    /** Whether any part of {@code view} takes the focus it is given. */
    static boolean takesFocus(View view) {
        boolean takes = false;
        for (View part : parts(view)) {
            takes |= part.requestFocus();
        }
        return takes;
    }

    /** Has the controls go about it as on Android {@code sdk} (0: as on this one). */
    static void controlsAs(int sdk) {
        RnViews.sdk = sdk == 0 ? Build.VERSION.SDK_INT : sdk;
    }

    /** Has secure storage look its key up as on Android {@code sdk} (0: as on this one). */
    static void keystoreAs(int sdk) {
        RnServices.keystoreSdk = sdk == 0 ? Build.VERSION.SDK_INT : sdk;
    }

    /** {@link RnLostKeystore#has}. */
    static boolean hasKey(String alias) throws Exception {
        return RnLostKeystore.has(alias);
    }

    /** {@link RnLostKeystore#forget}. */
    static void forgetKey() throws Exception {
        RnLostKeystore.forget();
    }

    /** {@link RnTlsServer#connections}. */
    static int tlsConnections() {
        return RnTlsServer.connections();
    }

    /** {@link RnTlsServer#cache}. */
    static void httpCache(boolean on) throws Exception {
        RnTlsServer.cache(RnServices.context(), on);
    }

    /** {@link RnTlsServer#trusted}. */
    static void tlsTrusted(boolean on) throws Exception {
        RnTlsServer.trusted(on);
    }

    /** What reaches the application of a share of the item {@code uri}. */
    static String[] shared(String uri) {
        Intent intent = new Intent(Intent.ACTION_SEND).setType("image/*")
            .putExtra(Intent.EXTRA_STREAM, android.net.Uri.parse(uri));
        return RnDocuments.shared(RnServices.context(), intent).toArray(new String[0]);
    }

    /** Of a class only this package has: to another application, one nobody knows. */
    public static final class Unknown implements android.os.Parcelable {
        public static final Creator<Unknown> CREATOR = new Creator<Unknown>() {
            @Override
            public Unknown createFromParcel(android.os.Parcel in) {
                return new Unknown();
            }

            @Override
            public Unknown[] newArray(int size) {
                return new Unknown[size];
            }
        };

        @Override
        public int describeContents() {
            return 0;
        }

        @Override
        public void writeToParcel(android.os.Parcel out, int flags) {}
    }

    /** {@code intent} as it arrives from another process, whose classes are not known here. */
    private static Intent arrived(Intent intent) {
        android.os.Parcel parcel = android.os.Parcel.obtain();
        try {
            intent.writeToParcel(parcel, 0);
            parcel.setDataPosition(0);
            Intent arrived = Intent.CREATOR.createFromParcel(parcel);
            arrived.setExtrasClassLoader(String.class.getClassLoader());
            return arrived;
        } finally {
            parcel.recycle();
        }
    }

    /** Extras that hold a value of no kind Android has. */
    private static android.os.Bundle garbled() {
        android.os.Parcel parcel = android.os.Parcel.obtain();
        try {
            parcel.writeInt(0);
            parcel.writeInt(0x4C444E42);
            int start = parcel.dataPosition();
            parcel.writeInt(1);
            parcel.writeString("x");
            parcel.writeInt(99);
            parcel.writeInt(0);
            int length = parcel.dataPosition() - start;
            parcel.setDataPosition(0);
            parcel.writeInt(length);
            parcel.setDataPosition(0);
            return parcel.readBundle(null);
        } finally {
            parcel.recycle();
        }
    }

    /** What another application can send that no honest one does; an address is one to open. */
    static Intent strange(String how) {
        if (how.indexOf(':') > 0) {
            return arrived(new Intent(Intent.ACTION_VIEW, Uri.parse(how)));
        }
        android.net.Uri document = android.net.Uri.parse("content://settings/system/font_scale");
        java.util.ArrayList<android.os.Parcelable> several = new java.util.ArrayList<>();
        Intent one = new Intent(Intent.ACTION_SEND).setType("text/x-rustnative")
            .putExtra(Intent.EXTRA_TEXT, "words");
        Intent more = new Intent(Intent.ACTION_SEND_MULTIPLE).setType("text/x-rustnative")
            .putExtra(Intent.EXTRA_TEXT, "words");
        switch (how) {
            case "a string":
                return arrived(one.putExtra(Intent.EXTRA_STREAM, document.toString()));
            case "a point":
                return arrived(one.putExtra(Intent.EXTRA_STREAM, new android.graphics.Point(1, 2)));
            case "a list for one":
                several.add(document);
                return arrived(one.putParcelableArrayListExtra(Intent.EXTRA_STREAM, several));
            case "an unknown class":
                return arrived(one.putExtra(Intent.EXTRA_STREAM, new Unknown()));
            case "garbled extras":
                return one.replaceExtras(garbled());
            case "strings":
                return arrived(more.putStringArrayListExtra(Intent.EXTRA_STREAM,
                    new java.util.ArrayList<>(java.util.Arrays.asList(document.toString()))));
            case "one for a list":
                return arrived(more.putExtra(Intent.EXTRA_STREAM, document));
            case "a mixture":
                several.add(new android.graphics.Point(1, 2));
                several.add(null);
                several.add(document);
                return arrived(more.putParcelableArrayListExtra(Intent.EXTRA_STREAM, several));
            case "numbers":
                return arrived(one.putExtra(Intent.EXTRA_TEXT, 7).putExtra(Intent.EXTRA_SUBJECT, 8)
                    .putExtra(Intent.EXTRA_STREAM, document));
            case "half a character":
                return arrived(one.putExtra(Intent.EXTRA_TEXT, "a\ud800b"));
            case "a clip":
                one.setClipData(android.content.ClipData.newIntent("", new Intent().putExtra("x", new Unknown())));
                return arrived(one);
            case "no address":
                return arrived(new Intent(Intent.ACTION_VIEW).putExtra("x", new Unknown()));
            default:
                return arrived(one.putExtra(Intent.EXTRA_STREAM, document));
        }
    }

    /**
     * What the application is told of a share: {@code how} is the intent's
     * type (or nothing), then the words (or nothing), then the documents,
     * each after a {@code |}. More than one is a share of several.
     */
    static String[] told(String how) {
        String[] parts = how.split("\\|", -1);
        Intent intent = new Intent(parts.length > 3 ? Intent.ACTION_SEND_MULTIPLE : Intent.ACTION_SEND);
        if (!parts[0].isEmpty()) {
            intent.setType(parts[0]);
        }
        if (!parts[1].isEmpty()) {
            intent.putExtra(Intent.EXTRA_TEXT, parts[1]);
        }
        java.util.ArrayList<android.os.Parcelable> documents = new java.util.ArrayList<>();
        for (int i = 2; i < parts.length; i++) {
            documents.add(Uri.parse(parts[i]));
        }
        if (documents.size() > 1) {
            intent.putParcelableArrayListExtra(Intent.EXTRA_STREAM, documents);
        } else if (!documents.isEmpty()) {
            intent.putExtra(Intent.EXTRA_STREAM, documents.get(0));
        }
        return RnIntents.describe(arrived(intent));
    }

    /** What a drop of an intent brings whose extras cannot be read, beside some words. */
    static String dropsStrange() {
        Intent unreadable = arrived(new Intent().putExtra("x", new Unknown()));
        android.content.ClipData clip = android.content.ClipData.newPlainText("", "words");
        clip.addItem(new android.content.ClipData.Item(unreadable));
        return RnDocuments.dropped(RnServices.context(), clip);
    }

    /** Has the application remember no permission it asked for. */
    static void forgetAsked() {
        RnServices.context().getSharedPreferences("rustnative.permissions",
            android.content.Context.MODE_PRIVATE).edit().clear().commit();
    }

    /** Has an activity that is not Rust Native's in front of {@code activity}. */
    static void openHost(android.app.Activity activity) {
        activity.startActivity(new Intent(activity, RnTestHost.class));
    }

    /** How many of those there were by now, and 0 while the last is not in front. */
    static int hosts() {
        return RnTestHost.last != null && RnTestHost.last.resumed ? RnTestHost.made : 0;
    }

    /** Makes it anew, as Android does when the device is turned. */
    static void remakeHost() {
        RnTestHost.last.recreate();
    }

    /**
     * It ends, a moment after it asked for a permission: however long the
     * suite took for that.
     */
    static void endHost() throws ReflectiveOperationException {
        java.lang.reflect.Field open = RnServices.class.getDeclaredField("open");
        open.setAccessible(true);
        Object question = open.get(null);
        if (question != null) {
            java.lang.reflect.Field since = question.getClass().getDeclaredField("since");
            since.setAccessible(true);
            since.setLong(question, android.os.SystemClock.uptimeMillis() + 60_000);
        }
        RnTestHost.last.finish();
    }

    /** Whether what a launch from the launcher or a link, and from Recents, brings was told. */
    static boolean toldFrom(boolean recents) {
        return RnIntents.told(new Intent(Intent.ACTION_VIEW, Uri.parse("app://pay"))
            .addFlags(recents ? Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY : 0), false);
    }

    /** Whether a view made anew, in a host made anew, knows what the last one told. */
    static boolean embeddedKnows(boolean told) {
        RustNativeView last = new RustNativeView(RnServices.context());
        last.told = told;
        android.util.SparseArray<android.os.Parcelable> saved = new android.util.SparseArray<>();
        last.saveHierarchyState(saved);
        RustNativeView next = new RustNativeView(RnServices.context());
        next.restoreHierarchyState(saved);
        return next.told;
    }

    /** Whether a launch that asks for inspection gets it. */
    static boolean inspects(boolean debuggable) {
        return RnIntents.inspects(
            debuggable ? android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE : 0,
            new Intent().putExtra("dev.rustnative.inspect", true));
    }

    private static android.view.TextureView preview;
    private static android.graphics.SurfaceTexture shown;
    private static android.hardware.camera2.CameraDevice other;
    private static final java.util.Set<String> TAKEN = new java.util.HashSet<>();

    /** Follows which cameras somebody has; a preview of the first one, not in a window (main thread). */
    static void previews(android.app.Activity activity) {
        activity.getSystemService(android.hardware.camera2.CameraManager.class)
            .registerAvailabilityCallback(
                new android.hardware.camera2.CameraManager.AvailabilityCallback() {
                    @Override
                    public void onCameraAvailable(String id) {
                        TAKEN.remove(id);
                    }

                    @Override
                    public void onCameraUnavailable(String id) {
                        TAKEN.add(id);
                        takings++;
                    }
                }, null);
        preview = (android.view.TextureView) RnHost.camera(activity, 0);
    }

    /** The preview has a texture to show the camera on, or it is gone (main thread). */
    static void texture(boolean there) {
        android.view.TextureView.SurfaceTextureListener listener =
            preview.getSurfaceTextureListener();
        if (there) {
            shown = new android.graphics.SurfaceTexture(false);
            shown.setDefaultBufferSize(640, 480);
            listener.onSurfaceTextureAvailable(shown, 640, 480);
        } else {
            listener.onSurfaceTextureDestroyed(shown);
            shown.release();
        }
    }

    /** Takes the camera as another application does, or gives it back (main thread). */
    static void takeCamera(android.app.Activity activity, boolean take) throws Exception {
        if (!take) {
            other.close();
            return;
        }
        android.hardware.camera2.CameraManager manager =
            activity.getSystemService(android.hardware.camera2.CameraManager.class);
        manager.openCamera(manager.getCameraIdList()[0],
            new android.hardware.camera2.CameraDevice.StateCallback() {
                @Override
                public void onOpened(android.hardware.camera2.CameraDevice camera) {
                    other = camera;
                }

                @Override
                public void onDisconnected(android.hardware.camera2.CameraDevice camera) {
                    camera.close();
                }

                @Override
                public void onError(android.hardware.camera2.CameraDevice camera, int error) {
                    camera.close();
                }
            }, null);
    }

    /** Whether the taker has the camera (main thread). */
    static boolean tookCamera() {
        return other != null;
    }

    /** The preview's window is in front again (main thread). */
    static void inFront() {
        preview.onWindowFocusChanged(true);
    }

    private static int takings;

    /** How often a camera was taken since this was last asked (main thread). */
    static int takings() {
        int since = takings;
        takings = 0;
        return since;
    }

    /** Whether anybody has a camera (main thread). */
    static boolean cameraOn() {
        return !TAKEN.isEmpty();
    }

    /**
     * What the system says of {@code activity}'s window, in pixels: what its
     * bars, its cutout and the keyboard cover on the left, top, right and
     * bottom; its width and height; and its display's width.
     */
    static int[] window(Activity activity) {
        android.view.WindowManager windows = activity.getWindowManager();
        android.view.WindowMetrics window = windows.getCurrentWindowMetrics();
        android.graphics.Insets covered = activity.getWindow().getDecorView().getRootWindowInsets().getInsets(
            android.view.WindowInsets.Type.systemBars()
                | android.view.WindowInsets.Type.displayCutout()
                | android.view.WindowInsets.Type.ime());
        return new int[] {covered.left, covered.top, covered.right, covered.bottom,
            window.getBounds().width(), window.getBounds().height(),
            windows.getMaximumWindowMetrics().getBounds().width()};
    }

    /** What each of them covers of {@code activity}'s window, in pixels, as left, top, right and bottom. */
    static String covers(Activity activity) {
        android.view.WindowInsets insets = activity.getWindow().getDecorView().getRootWindowInsets();
        int[] all = RnInsets.read(insets);
        // Before Android 11 the keyboard is in with the bars, and not in what is stable.
        if (Build.VERSION.SDK_INT < 30 && all[3] > insets.getStableInsetBottom()) {
            all[11] = all[3];
        }
        StringBuilder said = new StringBuilder();
        String[] names = {"bars", "cutout", "keyboard"};
        for (int i = 0; i < names.length; i++) {
            said.append(i == 0 ? "" : ", ").append(names[i]).append(' ')
                .append(java.util.Arrays.toString(java.util.Arrays.copyOfRange(all, 4 * i, 4 * i + 4)));
        }
        return said.toString();
    }

    /** Gives the application the language {@code tag} (Android 13), or with "" the device's again. */
    static void language(Activity activity, String tag) {
        activity.getSystemService(android.app.LocaleManager.class)
            .setApplicationLocales(android.os.LocaleList.forLanguageTags(tag));
    }

    /** What is said of animations before Android 13. */
    static boolean animates(boolean setting, boolean animators) {
        return RnPlatform.animates(setting, animators);
    }

    /** The person answered a question about a permission, as the activity is told of it. */
    static void answered() {
        RnBridge.nativePermissions(-1, new String[0], new int[0]);
    }

    /** Hides the system's bars over {@code activity}, or shows them again. */
    static void bars(Activity activity, boolean shown) {
        android.view.WindowInsetsController bars = activity.getWindow().getInsetsController();
        if (shown) {
            bars.show(android.view.WindowInsets.Type.systemBars());
        } else {
            bars.hide(android.view.WindowInsets.Type.systemBars());
        }
    }

    private static android.app.Dialog cover;

    /** Takes the focus from {@code activity}'s window, which stays in sight, or gives it back. */
    static void cover(Activity activity, boolean covered) {
        if (covered) {
            cover = new android.app.Dialog(activity);
            cover.show();
        } else if (cover != null) {
            cover.dismiss();
            cover = null;
        }
    }

    /** Opens an empty activity of the suite's, in a task of its own. */
    static void openBeside(Activity activity) {
        activity.startActivity(new Intent().setClassName(activity, "android.app.Activity")
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_MULTIPLE_TASK));
    }

    /** Closes it. */
    static void closeBeside(Activity activity) {
        android.app.ActivityManager manager =
            (android.app.ActivityManager) activity.getSystemService(android.content.Context.ACTIVITY_SERVICE);
        for (android.app.ActivityManager.AppTask task : manager.getAppTasks()) {
            android.content.ComponentName first = task.getTaskInfo().baseIntent.getComponent();
            if (first != null && first.getClassName().equals("android.app.Activity")) {
                task.finishAndRemoveTask();
            }
        }
    }

    /** Brings the task of {@code activity} to the front, as the person does who comes back to it. */
    static void comeBack(Activity activity) {
        android.app.ActivityManager manager =
            (android.app.ActivityManager) activity.getSystemService(android.content.Context.ACTIVITY_SERVICE);
        for (android.app.ActivityManager.AppTask task : manager.getAppTasks()) {
            if (task.getTaskInfo().taskId == activity.getTaskId()) {
                task.moveToFront();
            }
        }
    }

    /**
     * Stands in for the system's folding component
     * ({@code androidx.window.extensions.layout.WindowLayoutComponent}) on a
     * device that does not fold. {@link RnPosture} finds its methods, and
     * those of what it tells, by name.
     */
    public static final class Folding {
        private static Folding standing;
        private java.util.function.Consumer<Object> told;

        public void addWindowLayoutInfoListener(Activity activity,
            java.util.function.Consumer<Object> listener) {
            told = listener;
        }
    }

    /** A {@code WindowLayoutInfo}, with one fold or none. */
    public static final class Layout {
        private final Fold fold;

        Layout(Fold fold) {
            this.fold = fold;
        }

        public List<Fold> getDisplayFeatures() {
            return fold == null ? java.util.Collections.<Fold>emptyList()
                : java.util.Collections.singletonList(fold);
        }
    }

    /** A half-opened {@code FoldingFeature}. */
    public static final class Fold {
        private final android.graphics.Rect bounds;

        Fold(android.graphics.Rect bounds) {
            this.bounds = bounds;
        }

        public android.graphics.Rect getBounds() {
            return bounds;
        }

        public int getType() {
            return 1;
        }

        public int getState() {
            return 2;
        }
    }

    /**
     * Whether an activity attached from now on hears of folds from
     * {@link Folding}, or again from the device's own component.
     */
    static void folds(boolean stand) throws ReflectiveOperationException {
        Folding.standing = stand ? new Folding() : null;
        set("component", Folding.standing);
        set("probed", stand);
    }

    private static void set(String name, Object value) throws ReflectiveOperationException {
        java.lang.reflect.Field field = RnPosture.class.getDeclaredField(name);
        field.setAccessible(true);
        field.set(null, value);
    }

    /** The device is half open, the fold at these pixels of the window. */
    static void halfOpen(int left, int top, int right, int bottom) {
        Folding.standing.told.accept(new Layout(
            new Fold(new android.graphics.Rect(left, top, right, bottom))));
    }

    /** It lies flat again, and nothing of it is left. */
    static void flat() {
        Folding.standing.told.accept(new Layout(null));
    }
}
