package dev.rustnative.android;

import android.app.Activity;
import android.app.Instrumentation;
import android.content.Context;
import android.content.Intent;
import android.os.Bundle;

/**
 * Runs the device suite (`rustnative_android`'s `device_tests`) inside a
 * real activity: `am instrument -r -w <package>/dev.rustnative.android.RnInstrumentation`.
 * Each test's start and outcome is reported with {@link #sendStatus} in the
 * shape `am instrument -r` prints, which `tools/android-device-test.sh`
 * reads. A `filter` argument (`-e filter <text>`) runs only the tests whose
 * names contain it.
 */
public class RnInstrumentation extends Instrumentation {
    private Bundle arguments;
    private int passed;
    private int failed;

    @Override
    public void onCreate(Bundle arguments) {
        super.onCreate(arguments);
        this.arguments = arguments;
        start();
    }

    @Override
    public void onStart() {
        super.onStart();
        Context context = getTargetContext();
        Intent intent = new Intent(context, RnTestActivity.class);
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK);
        Activity activity = startActivitySync(intent);
        waitForIdleSync();
        int lost = lostTouches((RnTestActivity) activity);
        if (lost > 0) {
            android.util.Log.w("RnInstrumentation", lost + " touches did not reach the window");
        }
        String filter = arguments != null ? arguments.getString("filter") : null;
        RnBridge.nativeRunTests(this, filter == null ? "" : filter);
        ((RnTestActivity) activity).end();
        Bundle results = new Bundle();
        results.putString(Instrumentation.REPORT_KEY_STREAMRESULT,
            "\nRust Native device suite: " + passed + " passed, " + failed + " failed\n");
        results.putInt("passed", passed);
        results.putInt("failed", failed);
        finish(failed == 0 ? Activity.RESULT_OK : Activity.RESULT_CANCELED, results);
    }

    /**
     * What becomes of an update nobody can be asked about yet (L6-F59): how
     * often its confirmation was started while the activity was paused, once
     * it was resumed, and after it was resumed again; what the wait for an
     * answer that never comes ends with; and how many sessions an earlier
     * process left are there after the next update was opened.
     */
    String[] unansweredUpdate(final Activity activity) throws java.io.IOException, InterruptedException {
        final Context context = getTargetContext();
        android.content.pm.PackageInstaller installer = context.getPackageManager().getPackageInstaller();
        android.content.pm.PackageInstaller.SessionParams params =
            new android.content.pm.PackageInstaller.SessionParams(
                android.content.pm.PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setAppPackageName(context.getPackageName());
        int stray = installer.createSession(params);
        final RnUpdateReceiver.Outcome outcome = RnUpdateReceiver.open(context, installer);
        final String action = "dev.rustnative.test.CONFIRM";
        // Counts what would be started, and starts nothing.
        ActivityMonitor asked = new ActivityMonitor(new android.content.IntentFilter(action), null, true);
        addMonitor(asked);
        String[] seen = new String[5];
        try {
            runOnMainSync(new Runnable() {
                @Override
                public void run() {
                    callActivityOnPause(activity);
                    new RnUpdateReceiver().onReceive(context, new Intent()
                        .putExtra(android.content.pm.PackageInstaller.EXTRA_SESSION_ID, outcome.session)
                        .putExtra(android.content.pm.PackageInstaller.EXTRA_STATUS,
                            android.content.pm.PackageInstaller.STATUS_PENDING_USER_ACTION)
                        .putExtra(Intent.EXTRA_INTENT, new Intent(action)));
                }
            });
            seen[0] = String.valueOf(asked.getHits());
            for (int i = 1; i <= 2; i++) {
                runOnMainSync(new Runnable() {
                    @Override
                    public void run() {
                        callActivityOnResume(activity);
                    }
                });
                seen[i] = String.valueOf(asked.getHits());
            }
            seen[3] = outcome.await(installer, 200);
        } finally {
            removeMonitor(asked);
            RnUpdateReceiver.forget(outcome.session);
            RnUpdateReceiver.abandon(installer, outcome.session);
        }
        seen[4] = installer.getSessionInfo(stray) == null ? "0" : "1";
        RnUpdateReceiver.abandon(installer, stray);
        return seen;
    }

    /** Tells the receiver of {@code session} what the installer would (main thread). */
    private static void tell(Context context, int session, int status, Intent more) {
        new RnUpdateReceiver().onReceive(context, more
            .putExtra(android.content.pm.PackageInstaller.EXTRA_SESSION_ID, session)
            .putExtra(android.content.pm.PackageInstaller.EXTRA_STATUS, status));
    }

    private static int created(Context context) throws java.io.IOException {
        android.content.pm.PackageInstaller.SessionParams params =
            new android.content.pm.PackageInstaller.SessionParams(
                android.content.pm.PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setAppPackageName(context.getPackageName());
        return context.getPackageManager().getPackageInstaller().createSession(params);
    }

    /** Resumes and pauses {@code activity}, as {@code steps} says: r and p. */
    private void go(final Activity activity, final String steps) {
        runOnMainSync(() -> {
            for (char step : steps.toCharArray()) {
                if (step == 'r') {
                    callActivityOnResume(activity);
                } else {
                    callActivityOnPause(activity);
                }
            }
        });
    }

    /**
     * How often an update's question was started: shown at once; the
     * activity back, just then; paused again, a while later; back for a
     * while, with no answer; back for a while again, once accepted; and,
     * for another update, back for a while once declined.
     */
    String[] lostQuestion(final Activity activity) throws java.io.IOException {
        final Context context = getTargetContext();
        final android.content.pm.PackageInstaller installer =
            context.getPackageManager().getPackageInstaller();
        final long later = RnUpdateReceiver.ANSWER_MILLIS + 1500;
        final String action = "dev.rustnative.test.CONFIRM";
        final Intent question = new Intent().putExtra(Intent.EXTRA_INTENT, new Intent(action));
        final int asking = android.content.pm.PackageInstaller.STATUS_PENDING_USER_ACTION;
        final int first = created(context);
        final int second = created(context);
        // Counts what would be started, and starts nothing.
        ActivityMonitor asked = new ActivityMonitor(new android.content.IntentFilter(action), null, true);
        String[] seen = new String[6];
        try {
            RnUpdateReceiver.expect(first);
            addMonitor(asked);
            runOnMainSync(() -> tell(context, first, asking, new Intent(question)));
            seen[0] = String.valueOf(asked.getHits());
            // The dialog is over it, and the activity comes back.
            go(activity, "pr");
            seen[1] = String.valueOf(asked.getHits());
            go(activity, "p");
            android.os.SystemClock.sleep(later);
            seen[2] = String.valueOf(asked.getHits());
            go(activity, "r");
            android.os.SystemClock.sleep(later);
            seen[3] = String.valueOf(asked.getHits());
            // An acceptance moves the session on.
            try (android.content.pm.PackageInstaller.Session session = installer.openSession(first)) {
                session.setStagingProgress(0.9f);
            }
            go(activity, "pr");
            android.os.SystemClock.sleep(later);
            seen[4] = String.valueOf(asked.getHits());
            RnUpdateReceiver.forget(first);

            RnUpdateReceiver.expect(second);
            runOnMainSync(() -> tell(context, second, asking, new Intent(question)));
            runOnMainSync(() -> tell(context, second,
                android.content.pm.PackageInstaller.STATUS_FAILURE_ABORTED, new Intent()));
            int before = asked.getHits();
            go(activity, "pr");
            android.os.SystemClock.sleep(later);
            seen[5] = String.valueOf(asked.getHits() - before);
        } finally {
            removeMonitor(asked);
            for (int session : new int[] {first, second}) {
                RnUpdateReceiver.forget(session);
                RnUpdateReceiver.abandon(installer, session);
            }
        }
        return seen;
    }

    /**
     * What the wait for an update ends with when it is declined, and when
     * its session goes without a word; and how many sessions are left when
     * the question comes to a process that did not ask.
     */
    String[] endedUpdates() throws java.io.IOException, InterruptedException {
        final Context context = getTargetContext();
        android.content.pm.PackageInstaller installer = context.getPackageManager().getPackageInstaller();
        final int declined = created(context);
        final int silent = created(context);
        final int strange = created(context);
        String[] ended = new String[3];
        try {
            RnUpdateReceiver.Outcome outcome = RnUpdateReceiver.expect(declined);
            runOnMainSync(() -> tell(context, declined,
                android.content.pm.PackageInstaller.STATUS_FAILURE_ABORTED,
                new Intent().putExtra(android.content.pm.PackageInstaller.EXTRA_STATUS_MESSAGE, "said")));
            ended[0] = outcome.await(installer, 60_000);
            outcome = RnUpdateReceiver.expect(silent);
            RnUpdateReceiver.abandon(installer, silent);
            ended[1] = outcome.await(installer, 60_000);
            runOnMainSync(() -> tell(context, strange,
                android.content.pm.PackageInstaller.STATUS_PENDING_USER_ACTION, new Intent()));
            // The installer may end it a moment after it was told to.
            for (int waited = 0; waited < 5000 && installer.getSessionInfo(strange) != null;
                waited += 50) {
                Thread.sleep(50);
            }
            ended[2] = installer.getSessionInfo(strange) == null ? "0" : "1";
        } finally {
            for (int session : new int[] {declined, silent, strange}) {
                RnUpdateReceiver.forget(session);
                RnUpdateReceiver.abandon(installer, session);
            }
        }
        return ended;
    }

    /**
     * Whether {@code activity} is the one in front: with another resumed
     * beside it, once that one paused, and once none is resumed (main
     * thread).
     */
    static String front(Activity activity) {
        Activity beside = new Activity();
        StringBuilder front = new StringBuilder();
        RnServices.resumed(activity, true);
        RnServices.resumed(beside, true);
        front.append(RnServices.resumed() == activity);
        RnServices.resumed(beside, false);
        front.append(' ').append(RnServices.resumed() == activity);
        RnServices.resumed(activity, false);
        front.append(' ').append(RnServices.resumed() == null);
        RnServices.resumed(activity, true);
        return front.toString();
    }

    /**
     * The UI automation, connected without suppressing accessibility
     * services, so a running TalkBack stays running while the suite reads
     * the tree.
     */
    android.app.UiAutomation automation() {
        android.app.UiAutomation automation =
            getUiAutomation(android.app.UiAutomation.FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES);
        android.accessibilityservice.AccessibilityServiceInfo info = automation.getServiceInfo();
        int wanted = android.accessibilityservice.AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS;
        if (info != null && (info.flags & wanted) == 0) {
            info.flags |= wanted;
            automation.setServiceInfo(info);
        }
        return automation;
    }

    /** Connects a service, and says whether the application's process knows that one listens. */
    boolean listenedTo() {
        automation();
        android.view.accessibility.AccessibilityManager manager =
            getTargetContext().getSystemService(android.view.accessibility.AccessibilityManager.class);
        for (int waited = 0; !manager.isEnabled() && waited < 5000; waited += 50) {
            android.os.SystemClock.sleep(50);
        }
        return manager.isEnabled();
    }

    /** Has the main thread run the suite's next task, in a message of its own. */
    static void postSuiteTask() {
        RnBridge.main().post(() -> RnBridge.nativeSuiteTask());
    }

    static boolean inTouchMode(Activity activity) {
        return activity.getWindow().getDecorView().isInTouchMode();
    }

    /**
     * Puts the device in touch mode or out of it, and says whether
     * {@code activity}'s window followed (instrumentation thread).
     */
    boolean touchMode(final Activity activity, final boolean on) {
        setInTouchMode(on);
        final boolean[] followed = new boolean[1];
        for (int waited = 0; waited < 5000; waited += 50) {
            runOnMainSync(() -> {
                followed[0] = inTouchMode(activity) == on;
                if (!followed[0]) {
                    // Before Android 13 a window hears of it only as the
                    // window manager lays it out again.
                    activity.getWindow().setAttributes(activity.getWindow().getAttributes());
                }
            });
            if (followed[0]) {
                return true;
            }
            android.os.SystemClock.sleep(50);
        }
        return false;
    }

    /**
     * Touches {@code activity}'s window, which shows nothing yet, until a
     * touch reaches it, and counts those that did not. On a phone the first
     * tap of the suite was lost now and then: the window had the focus, but
     * no touch reached it, and {@code sendPointerSync} does not say so.
     */
    private int lostTouches(RnTestActivity activity) {
        final android.view.View window = activity.getWindow().getDecorView();
        int lost = 0;
        for (; lost < 100 && !activity.touched; lost++) {
            if (lost > 0) {
                android.os.SystemClock.sleep(100);
            }
            long now = android.os.SystemClock.uptimeMillis();
            // Cancelled: it is nobody's tap.
            for (int action : new int[] {
                android.view.MotionEvent.ACTION_DOWN, android.view.MotionEvent.ACTION_CANCEL}) {
                android.view.MotionEvent event = android.view.MotionEvent.obtain(now, now, action,
                    window.getWidth() / 2f, window.getHeight() / 2f, 0);
                event.setSource(android.view.InputDevice.SOURCE_TOUCHSCREEN);
                try {
                    sendPointerSync(event);
                } catch (IllegalArgumentException | SecurityException refused) {
                    // Another application's window is in front of this one.
                }
                event.recycle();
            }
            waitForIdleSync();
        }
        return activity.touched ? lost - 1 : lost;
    }

    /**
     * Gives {@code activity}'s window the focus, or takes it away as a
     * dialog does or the other half of a split screen, and says whether it
     * followed (instrumentation thread). A touch reaches it all the same.
     *
     * <p>A window that came to the front without the focus, as after {@link
     * #leaveAndReturn}, is still coming forward for Android 8 when it is given
     * the focus here, and Android shows a keyboard then for any text editor in
     * it. Newer versions have forgotten that by then. So it is forgotten here:
     * a keyboard that comes is one the application asked for.
     */
    boolean windowFocus(final Activity activity, final boolean on) {
        final int flag = android.view.WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE;
        runOnMainSync(() -> {
            if (on) {
                activity.getWindow().getAttributes().softInputMode &= ~android.view.WindowManager
                    .LayoutParams.SOFT_INPUT_IS_FORWARD_NAVIGATION;
            }
            activity.getWindow().setFlags(on ? 0 : flag, flag);
        });
        for (int waited = 0; waited < 10_000; waited += 50) {
            if (activity.hasWindowFocus() == on) {
                waitForIdleSync();
                return true;
            }
            android.os.SystemClock.sleep(50);
        }
        return false;
    }

    /** Whether the system serves {@code view} an input method (main thread). */
    static boolean served(android.view.View view) {
        return ((android.view.inputmethod.InputMethodManager) view.getContext()
            .getSystemService(Context.INPUT_METHOD_SERVICE)).isActive(view);
    }

    /** What the system does when the person goes back (main thread). */
    @SuppressWarnings("deprecation")
    static void goBack(Activity activity) {
        Object callback = ((RnActivity) activity).backCallback;
        if (android.os.Build.VERSION.SDK_INT >= 33 && callback != null) {
            ((android.window.OnBackInvokedCallback) callback).onBackInvoked();
        } else {
            activity.onBackPressed();
        }
    }

    /** Leaves {@code activity} for the launcher and returns to it (instrumentation thread). */
    void leaveAndReturn(final Activity activity) {
        final android.view.View window = activity.getWindow().getDecorView();
        runOnMainSync(() -> activity.moveTaskToBack(true));
        for (int waited = 0; waited < 10_000 && window.isShown()
            && window.getWindowVisibility() == android.view.View.VISIBLE; waited += 50) {
            android.os.SystemClock.sleep(50);
        }
        bringToFront();
        for (int waited = 0; waited < 10_000
            && window.getWindowVisibility() != android.view.View.VISIBLE; waited += 50) {
            android.os.SystemClock.sleep(50);
        }
    }

    /**
     * Whether keys reach {@code activity}'s window without the system's
     * keyboard seeing them first (instrumentation thread). A keyboard that
     * still holds the field of an earlier test takes a key for that field.
     */
    void keysPassTheKeyboard(final Activity activity, final boolean pass) {
        final int flag = android.view.WindowManager.LayoutParams.FLAG_ALT_FOCUSABLE_IM;
        final java.util.concurrent.CountDownLatch laidOut = new java.util.concurrent.CountDownLatch(1);
        runOnMainSync(() -> {
            activity.getWindow().setFlags(pass ? flag : 0, flag);
            // The window reads its flags as it is laid out, in the next frame.
            android.view.Choreographer frames = android.view.Choreographer.getInstance();
            frames.postFrameCallback(first -> frames.postFrameCallback(second -> laidOut.countDown()));
        });
        try {
            laidOut.await(5, java.util.concurrent.TimeUnit.SECONDS);
        } catch (InterruptedException stopped) {
            Thread.currentThread().interrupt();
        }
    }

    /**
     * Taps {@code view} in the middle near its lower edge, or drags a finger
     * from there a quarter of its width and back (instrumentation thread).
     */
    void tap(final android.view.View view, boolean drag) {
        final float[] at = new float[3];
        runOnMainSync(() -> {
            int[] corner = new int[2];
            view.getLocationOnScreen(corner);
            at[0] = corner[0] + view.getWidth() / 2f;
            at[1] = corner[1] + view.getHeight() * 7 / 8f;
            at[2] = view.getWidth() / 4f;
        });
        long down = android.os.SystemClock.uptimeMillis();
        int move = android.view.MotionEvent.ACTION_MOVE;
        int[] actions = drag
            ? new int[] {android.view.MotionEvent.ACTION_DOWN, move, move, android.view.MotionEvent.ACTION_UP}
            : new int[] {android.view.MotionEvent.ACTION_DOWN, android.view.MotionEvent.ACTION_UP};
        for (int step = 0; step < actions.length; step++) {
            float x = drag && step == 1 ? at[0] + at[2] : at[0];
            android.view.MotionEvent event = android.view.MotionEvent.obtain(
                down, android.os.SystemClock.uptimeMillis(), actions[step], x, at[1], 0);
            event.setSource(android.view.InputDevice.SOURCE_TOUCHSCREEN);
            try {
                sendPointerSync(event);
            } catch (IllegalArgumentException | SecurityException refused) {
                throw new IllegalStateException(android.view.MotionEvent.actionToString(actions[step])
                    + " at " + x + ", " + at[1] + ": " + refused, refused);
            }
            event.recycle();
        }
    }

    private final StringBuilder announced = new StringBuilder();

    /**
     * Keeps the text of each announcement a service is sent, for
     * {@link #announced}. Returns once the application knows that one
     * listens: before, it announces nothing.
     */
    void hearAnnouncements() {
        final String ours = getTargetContext().getPackageName();
        automation().setOnAccessibilityEventListener(
            new android.app.UiAutomation.OnAccessibilityEventListener() {
                @Override
                public void onAccessibilityEvent(android.view.accessibility.AccessibilityEvent event) {
                    if (event.getEventType()
                            == android.view.accessibility.AccessibilityEvent.TYPE_ANNOUNCEMENT
                        && ours.contentEquals(String.valueOf(event.getPackageName()))) {
                        synchronized (announced) {
                            for (CharSequence text : event.getText()) {
                                announced.append(text).append('\n');
                            }
                        }
                    }
                }
            });
        android.view.accessibility.AccessibilityManager manager =
            (android.view.accessibility.AccessibilityManager) getTargetContext()
                .getSystemService(android.content.Context.ACCESSIBILITY_SERVICE);
        long until = android.os.SystemClock.uptimeMillis() + 10_000;
        while (!manager.isEnabled()) {
            if (android.os.SystemClock.uptimeMillis() > until) {
                throw new AssertionError("accessibility is not enabled after 10 s");
            }
            android.os.SystemClock.sleep(20);
        }
    }

    /** The announcements since {@link #hearAnnouncements}, a line each. */
    String announced() {
        synchronized (announced) {
            return announced.toString();
        }
    }

    /** Presses and releases a game controller's button (instrumentation thread). */
    void gamepadButton(int code) {
        long now = android.os.SystemClock.uptimeMillis();
        for (int action : new int[] {android.view.KeyEvent.ACTION_DOWN, android.view.KeyEvent.ACTION_UP}) {
            sendKeySync(new android.view.KeyEvent(now, now, action, code, 0, 0, -1, 0, 0,
                android.view.InputDevice.SOURCE_GAMEPAD));
        }
    }

    /**
     * Composes {@code composing}, then commits {@code committed}, through
     * the connection a focused custom text target offers an input method
     * (main thread).
     */
    static boolean ime(android.view.View view, String composing, String committed) {
        android.view.inputmethod.InputConnection connection =
            RnInput.connect(view, new android.view.inputmethod.EditorInfo());
        if (connection == null) {
            return false;
        }
        connection.setComposingText(composing, 1);
        connection.commitText(committed, 1);
        // A keyboard that finishes what it is composing without a commit of
        // its own: the text stays.
        connection.setComposingText("kept", 1);
        connection.finishComposingText();
        return true;
    }

    private static android.view.inputmethod.InputConnection held;

    /**
     * Composes {@code text} through a connection to {@code view} that is then
     * held; with no text, that one finishes, as when the system closes it.
     */
    static boolean composeHeld(android.view.View view, String text) {
        if (text.isEmpty()) {
            return held.finishComposingText();
        }
        held = RnInput.connect(view, new android.view.inputmethod.EditorInfo());
        return held != null && held.setComposingText(text, 1);
    }

    /**
     * Does {@code what} as a keyboard would, through one connection to
     * {@code view}, and says what text it then finds before the caret.
     */
    static String type(android.view.View view, String what, String text, int first, int second) {
        switch (what) {
            case "connect":
                held = RnInput.connect(view, new android.view.inputmethod.EditorInfo());
                break;
            case "current":
                held = RnInput.current.get();
                break;
            case "commit":
                held.commitText(text, 1);
                break;
            case "compose":
                held.setComposingText(text, 1);
                break;
            case "delete":
                held.deleteSurroundingText(first, second);
                break;
            case "replace":
                // Of the class: before Android 14 the interface has none.
                ((RnInput) held).replaceText(first, second, text, 1, null);
                break;
            case "delete points":
                held.deleteSurroundingTextInCodePoints(first, second);
                break;
            case "compose again":
                held.setComposingRegion(first, second);
                break;
            case "finish":
                held.finishComposingText();
                break;
            default:
                break;
        }
        return held.getTextBeforeCursor(1_000, 0).toString();
    }

    /** Which connection is the last one made: another number is another one. */
    static int connection() {
        return System.identityHashCode(RnInput.current.get());
    }

    /**
     * What an input method is told of a custom text target's caret, on
     * screen: left, top, bottom; empty if the target would not say.
     */
    static float[] caretOnScreen(android.view.View view) {
        android.view.inputmethod.InputConnection connection =
            RnInput.connect(view, new android.view.inputmethod.EditorInfo());
        if (connection == null || !connection.requestCursorUpdates(
            android.view.inputmethod.InputConnection.CURSOR_UPDATE_IMMEDIATE
                | android.view.inputmethod.InputConnection.CURSOR_UPDATE_MONITOR)) {
            return new float[0];
        }
        return onScreen(RnInput.anchor(view));
    }

    private static float[] onScreen(android.view.inputmethod.CursorAnchorInfo anchor) {
        if (anchor == null) {
            return new float[0];
        }
        float[] corners = {anchor.getInsertionMarkerHorizontal(),
            anchor.getInsertionMarkerTop(), anchor.getInsertionMarkerHorizontal(),
            anchor.getInsertionMarkerBottom()};
        anchor.getMatrix().mapPoints(corners);
        return new float[] {corners[0], corners[1], corners[3]};
    }

    /** The connection {@link #followCaret} made: only the input method would hold it. */
    private static RnInput following;

    /** Follows {@code view}'s caret as an input method does, or no longer. */
    static void followCaret(android.view.View view, boolean on) {
        if (on) {
            following = (RnInput) RnInput.connect(view, new android.view.inputmethod.EditorInfo());
            following.requestCursorUpdates(
                android.view.inputmethod.InputConnection.CURSOR_UPDATE_MONITOR);
        } else {
            following.closeConnection();
        }
    }

    /** What it was last told ({@link #caretOnScreen}), and whether it follows still. */
    static float[] caretFollowed() {
        return onScreen(following.told);
    }

    static boolean followsCaret() {
        return following.watched != null;
    }

    /** Hands {@code activity} what any application can send the launcher's, with the extras a tap once was. */
    void forgeOldTap(final Activity activity, final String action) {
        runOnMainSync(new Runnable() {
            @Override
            public void run() {
                callActivityOnNewIntent(activity, new Intent(Intent.ACTION_MAIN)
                    .putExtra("dev.rustnative.surface", "notification")
                    .putExtra("dev.rustnative.action", action));
            }
        });
    }

    /** Hands {@code activity} the intent {@link RnProbe#strange} makes of {@code how}. */
    void sendStrange(final Activity activity, final String how) {
        final Intent intent = RnProbe.strange(how);
        runOnMainSync(() -> callActivityOnNewIntent(activity, intent));
    }

    private ActivityMonitor opener;
    private volatile String[] opened = new String[0];

    /** Keeps what opens a URL from starting, and has {@link #opened} say what it was asked, or no longer. */
    void watchUrls(boolean on) {
        if (!on) {
            removeMonitor(opener);
            return;
        }
        opener = new ActivityMonitor() {
            @Override
            public ActivityResult onStartActivity(Intent intent) {
                if (!Intent.ACTION_VIEW.equals(intent.getAction())) {
                    return null;
                }
                opened = new String[] {intent.getAction(), intent.getDataString()};
                return new ActivityResult(Activity.RESULT_CANCELED, null);
            }
        };
        addMonitor(opener);
    }

    /** What was last asked to open a URL since it was last asked here: the action, and the URL. */
    String[] opened() {
        String[] last = opened;
        opened = new String[0];
        return last;
    }

    /** Presses {@code code}, or lets it go. */
    void key(int code, boolean down) {
        sendKeySync(new android.view.KeyEvent(
            down ? android.view.KeyEvent.ACTION_DOWN : android.view.KeyEvent.ACTION_UP, code));
    }

    private ActivityMonitor chooser;

    /** Keeps the share sheet from opening, and counts it ({@link #choosers}). */
    void watchChoosers() {
        offered = null;
        chooser = new ActivityMonitor() {
            @Override
            public ActivityResult onStartActivity(Intent intent) {
                if (!Intent.ACTION_CHOOSER.equals(intent.getAction())) {
                    return null;
                }
                offered = intent.getParcelableExtra(Intent.EXTRA_INTENT);
                return new ActivityResult(Activity.RESULT_CANCELED, null);
            }
        };
        addMonitor(chooser);
    }

    /** How often the share sheet was asked for since {@link #watchChoosers}. */
    int choosers() {
        waitForIdleSync();
        removeMonitor(chooser);
        return chooser.getHits();
    }

    private volatile Intent offered;

    /**
     * What the share sheet was asked to offer since {@link #watchChoosers}:
     * the action, the type, the text, and the subject.
     */
    String[] offered() {
        if (choosers() == 0 || offered == null) {
            return new String[0];
        }
        return new String[] {offered.getAction(), offered.getType(),
            offered.getStringExtra(Intent.EXTRA_TEXT), offered.getStringExtra(Intent.EXTRA_SUBJECT)};
    }

    /**
     * Taps {@code surface}'s {@code action} as its notification or widget
     * does, and waits for the application to be brought forward. The
     * launcher activity itself is kept from starting: it would take the
     * primary window from the test activity.
     */
    boolean tapSurface(String surface, String action) throws Exception {
        ActivityMonitor launcher = new ActivityMonitor(RnActivity.class.getName(), null, true);
        addMonitor(launcher);
        try {
            RnSurfaceActivity.pending(getTargetContext(), surface, action).send();
            for (int waited = 0; waited < 10000 && launcher.getHits() == 0; waited += 50) {
                android.os.SystemClock.sleep(50);
            }
            waitForIdleSync();
            return launcher.getHits() > 0;
        } finally {
            removeMonitor(launcher);
        }
    }

    /**
     * The root of this application's window, or null: the active window may
     * be another one (a screen reader's own tutorial over it, say). A test
     * says what it read, and what another program shows is not for its log.
     */
    android.view.accessibility.AccessibilityNodeInfo ourRoot() {
        android.app.UiAutomation automation = automation();
        if (android.os.Build.VERSION.SDK_INT < 29) {
            // Before Android 10 a service keeps the nodes of what is gone when
            // the view that tells of the change is one it does not see, as a
            // layout is (`AccessibilityCache.clearSubTreeRecursiveLocked`).
            // This empties what it kept.
            automation.setServiceInfo(automation.getServiceInfo());
        }
        String ours = getTargetContext().getPackageName();
        for (android.view.accessibility.AccessibilityWindowInfo window : automation.getWindows()) {
            android.view.accessibility.AccessibilityNodeInfo root = window.getRoot();
            if (root != null && ours.contentEquals(root.getPackageName())) {
                return root;
            }
        }
        android.view.accessibility.AccessibilityNodeInfo active = automation.getRootInActiveWindow();
        return active != null && ours.contentEquals(String.valueOf(active.getPackageName()))
            ? active : null;
    }

    /**
     * The active window's accessibility tree, one node per line:
     * depth, class, text, content description, view id, flags (c checkable,
     * C checked, s selected, h heading, k clickable, f focusable, a
     * accessibility-focused, e enabled), range (min:max:current), state
     * description, the text of the node labelling it, role description,
     * bounds on screen — separated by tabs.
     */
    String dumpAccessibility() {
        android.view.accessibility.AccessibilityNodeInfo root = null;
        for (int attempt = 0; attempt < 50 && root == null; attempt++) {
            root = ourRoot();
            if (root == null) {
                android.os.SystemClock.sleep(100);
            }
        }
        StringBuilder out = new StringBuilder();
        if (root != null) {
            dump(root, 0, out);
        }
        return out.toString();
    }

    private static void dump(android.view.accessibility.AccessibilityNodeInfo node, int depth,
        StringBuilder out) {
        StringBuilder flags = new StringBuilder();
        if (node.isCheckable()) flags.append('c');
        if (node.isChecked()) flags.append('C');
        if (node.isSelected()) flags.append('s');
        if (node.getActionList().contains(
            android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction.ACTION_SELECT)) flags.append('S');
        if (node.getActionList().contains(
            android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction.ACTION_CLEAR_SELECTION)) flags.append('L');
        if (android.os.Build.VERSION.SDK_INT >= 28 && node.isHeading()) flags.append('h');
        if (node.isClickable()) flags.append('k');
        if (node.isFocusable()) flags.append('f');
        if (node.isAccessibilityFocused()) flags.append('a');
        if (node.isEnabled()) flags.append('e');
        if (node.isPassword()) flags.append('p');
        android.view.accessibility.AccessibilityNodeInfo.RangeInfo range = node.getRangeInfo();
        android.view.accessibility.AccessibilityNodeInfo labeledBy = node.getLabeledBy();
        android.graphics.Rect bounds = new android.graphics.Rect();
        node.getBoundsInScreen(bounds);
        CharSequence role = node.getExtras().getCharSequence(RnAccess.ROLE_DESCRIPTION);
        CharSequence state = android.os.Build.VERSION.SDK_INT >= 30 ? node.getStateDescription() : null;
        out.append(depth).append('\t')
            .append(node.getClassName()).append('\t')
            .append(clean(node.getText())).append('\t')
            .append(clean(node.getContentDescription())).append('\t')
            .append(clean(node.getViewIdResourceName())).append('\t')
            .append(flags).append('\t')
            .append(range == null ? "" : range.getMin() + ":" + range.getMax() + ":" + range.getCurrent())
            .append('\t').append(clean(state)).append('\t')
            .append(labeledBy == null ? "" : clean(labeledBy.getText())).append('\t')
            .append(clean(role)).append('\t')
            .append(bounds.flattenToString()).append('\n');
        for (int i = 0; i < node.getChildCount(); i++) {
            android.view.accessibility.AccessibilityNodeInfo child = node.getChild(i);
            if (child != null) {
                dump(child, depth + 1, out);
            }
        }
    }

    private static String clean(CharSequence text) {
        return text == null ? "" : text.toString().replace('\t', ' ').replace('\n', ' ');
    }

    /**
     * Performs accessibility {@code action} (with a progress {@code value}
     * for {@code ACTION_SET_PROGRESS}) on the first node whose view id, or
     * else content description, is {@code key}, the way a screen reader
     * does. Returns whether a node took it.
     */
    boolean performAccessibilityAction(String key, int action, float value) {
        android.view.accessibility.AccessibilityNodeInfo node = shown(key);
        if (node == null) {
            return false;
        }
        android.os.Bundle arguments = new android.os.Bundle();
        arguments.putFloat(
            android.view.accessibility.AccessibilityNodeInfo.ACTION_ARGUMENT_PROGRESS_VALUE, value);
        return node.performAction(action, arguments);
    }

    /**
     * Presses the first link in the text of the node {@code key}, as a screen
     * reader does. Returns whether it was told of one.
     */
    boolean pressLink(String key) {
        android.view.accessibility.AccessibilityNodeInfo node = shown(key);
        CharSequence text = node == null ? null : node.getText();
        if (!(text instanceof android.text.Spanned)) {
            return false;
        }
        android.text.style.ClickableSpan[] links = ((android.text.Spanned) text)
            .getSpans(0, text.length(), android.text.style.ClickableSpan.class);
        if (links.length == 0) {
            return false;
        }
        links[0].onClick(null);
        return true;
    }

    /** The node {@code key} of what is shown now, or null. */
    private android.view.accessibility.AccessibilityNodeInfo shown(String key) {
        android.view.accessibility.AccessibilityNodeInfo node = null;
        // What was just launched reaches the service a moment later: until
        // then it has the nodes of what was there before, which are gone.
        for (int waited = 0; node == null && waited < 5000; waited += 50) {
            android.view.accessibility.AccessibilityNodeInfo root = ourRoot();
            node = root == null ? null : find(root, key);
            if (node != null && !node.refresh()) {
                node = null;
            }
            if (node == null) {
                android.os.SystemClock.sleep(50);
            }
        }
        return node;
    }

    private static android.view.accessibility.AccessibilityNodeInfo find(
        android.view.accessibility.AccessibilityNodeInfo node, String key) {
        if (key.equals(node.getViewIdResourceName())
            || (node.getContentDescription() != null
                && key.contentEquals(node.getContentDescription()))) {
            return node;
        }
        for (int i = 0; i < node.getChildCount(); i++) {
            android.view.accessibility.AccessibilityNodeInfo child = node.getChild(i);
            if (child != null) {
                android.view.accessibility.AccessibilityNodeInfo found = find(child, key);
                if (found != null) {
                    return found;
                }
            }
        }
        return null;
    }

    /**
     * Presses, in Android's own question about a permission, the button whose
     * id ends in one of {@code ids}, or with no ids says whether one is up.
     */
    boolean pressInPrompt(String[] ids) {
        for (android.view.accessibility.AccessibilityWindowInfo window : automation().getWindows()) {
            android.view.accessibility.AccessibilityNodeInfo root = window.getRoot();
            if (root == null || root.getPackageName() == null
                || !root.getPackageName().toString().endsWith(".permissioncontroller")) {
                continue;
            }
            for (String id : ids) {
                for (android.view.accessibility.AccessibilityNodeInfo node :
                    root.findAccessibilityNodeInfosByViewId(
                        "com.android.permissioncontroller:id/" + id)) {
                    if (node.isVisibleToUser() && node.isEnabled()) {
                        return node.performAction(
                            android.view.accessibility.AccessibilityNodeInfo.ACTION_CLICK);
                    }
                }
            }
            return ids.length == 0;
        }
        return false;
    }

    /** Brings the test activity back in front of whatever covers it. */
    void bringToFront() {
        Intent intent = new Intent(getTargetContext(), RnTestActivity.class);
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_REORDER_TO_FRONT);
        getTargetContext().startActivity(intent);
        waitForIdleSync();
    }

    /** Whether a screen reader is exploring by touch now. */
    boolean touchExploration() {
        android.view.accessibility.AccessibilityManager manager =
            (android.view.accessibility.AccessibilityManager) getTargetContext()
                .getSystemService(android.content.Context.ACCESSIBILITY_SERVICE);
        return manager != null && manager.isTouchExplorationEnabled();
    }

    /** Runs {@code command} as the shell user and returns its output (Rust calls it). */
    String shell(String command) {
        android.os.ParcelFileDescriptor output = automation().executeShellCommand(command);
        StringBuilder text = new StringBuilder();
        try (java.io.InputStream stream =
                 new android.os.ParcelFileDescriptor.AutoCloseInputStream(output)) {
            byte[] buffer = new byte[4096];
            int read;
            while ((read = stream.read(buffer)) > 0) {
                text.append(new String(buffer, 0, read, java.nio.charset.StandardCharsets.UTF_8));
            }
        } catch (java.io.IOException failed) {
            return "";
        }
        return text.toString();
    }

    /** What the {@code uinput} command reads: its device is there while it is open. */
    private java.io.OutputStream device;

    /**
     * Plugs in an input device as the kernel sees one, until {@link #pull}:
     * {@code events} are its {@code UI_SET_EVBIT}s, {@code keys} and
     * {@code axes} the buttons and the relative axes it has.
     */
    void plug(String events, String keys, String axes) throws java.io.IOException {
        android.os.ParcelFileDescriptor[] ends = automation().executeShellCommandRw("uinput -");
        ends[0].close();
        device = new android.os.ParcelFileDescriptor.AutoCloseOutputStream(ends[1]);
        tellDevice("{\"id\":1,\"command\":\"register\",\"name\":\"Suite device\",\"vid\":6353,"
            + "\"pid\":43981,\"bus\":\"usb\",\"configuration\":[{\"type\":100,\"data\":[" + events
            + "]},{\"type\":101,\"data\":[" + keys + "]},{\"type\":102,\"data\":[" + axes + "]}]}");
    }

    /** Moves it a little way: EV_REL REL_X, EV_REL REL_Y, EV_SYN. */
    void nudge() throws java.io.IOException {
        tellDevice("{\"id\":1,\"command\":\"inject\",\"events\":[2,0,5,2,1,5,0,0,0]}");
    }

    void pull() throws java.io.IOException {
        if (device != null) {
            device.close();
            device = null;
        }
    }

    private void tellDevice(String words) throws java.io.IOException {
        device.write((words + "\n").getBytes(java.nio.charset.StandardCharsets.UTF_8));
        device.flush();
    }

    /** Reports one test: status 1 started, 0 passed, -2 failed, -3 skipped (Rust calls it). */
    void report(String name, int status, String message) {
        Bundle bundle = new Bundle();
        bundle.putString("class", "rustnative");
        bundle.putString("test", name);
        if (status == 0) {
            passed++;
        } else if (status == -2) {
            failed++;
            bundle.putString("stack", message);
        } else if (status == -3) {
            bundle.putString("skipped", message);
        }
        if (message != null) {
            bundle.putString(Instrumentation.REPORT_KEY_STREAMRESULT,
                (status == -2 ? "FAILED " : status == -3 ? "skipped " : "") + name + ": " + message + "\n");
        }
        sendStatus(status, bundle);
    }
}
