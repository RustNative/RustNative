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

    /** Shows the soft keyboard in {@code view}'s window for no view in it, if Android has a way to (API 30). */
    static boolean showKeyboard(View view) {
        if (Build.VERSION.SDK_INT < 30) {
            return false;
        }
        view.getWindowInsetsController().show(android.view.WindowInsets.Type.ime());
        return true;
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

    /** How long pending job {@code id} may wait for its constraints (0: for ever), or -1 when it is not pending. */
    static long jobDelay(int id) {
        android.app.job.JobInfo job = RnServices.context()
            .getSystemService(android.app.job.JobScheduler.class).getPendingJob(id);
        return job == null ? -1 : job.getMaxExecutionDelayMillis();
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
            if (Build.VERSION.SDK_INT >= 28 && textView.getTypeface() != null) {
                weight = textView.getTypeface().getWeight();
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

    private static final List<WeakReference<View>> SEEN = new ArrayList<>();

    /** Watches {@code view} and everything in it ({@link #leaked}). */
    static void watch(View view) {
        SEEN.add(new WeakReference<>(view));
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

    /**
     * How many of the views watched something still holds: all were taken
     * out of the tree, so one in a window yet is as much left behind as one
     * out of it. Forgets them.
     */
    static int leaked() {
        int held = 0;
        // A weak reference may outlive one collection, and a view a few of
        // them (Android 17 took 1.5 s to let the last one go).
        for (int attempt = 0; attempt < 200; attempt++) {
            Runtime.getRuntime().gc();
            System.runFinalization();
            held = 0;
            for (WeakReference<View> seen : SEEN) {
                if (seen.get() != null) {
                    held++;
                }
            }
            if (held == 0) {
                break;
            }
            android.os.SystemClock.sleep(50);
        }
        SEEN.clear();
        return held;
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

    /** What another application can send that no honest one does. */
    static Intent strange(String how) {
        android.net.Uri document = android.net.Uri.parse("content://settings/system/font_scale");
        java.util.ArrayList<android.os.Parcelable> several = new java.util.ArrayList<>();
        Intent one = new Intent(Intent.ACTION_SEND).setType("image/png")
            .putExtra(Intent.EXTRA_TEXT, "words");
        Intent more = new Intent(Intent.ACTION_SEND_MULTIPLE).setType("image/png")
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
            case "an address that is no path":
                return arrived(new Intent(Intent.ACTION_VIEW, android.net.Uri.parse("mailto:a")));
            case "no address":
                return arrived(new Intent(Intent.ACTION_VIEW).putExtra("x", new Unknown()));
            default:
                return arrived(one.putExtra(Intent.EXTRA_STREAM, document));
        }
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
