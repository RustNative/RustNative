package dev.rustnative.android;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.hardware.input.InputManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.MessageQueue;
import android.view.Choreographer;
import android.view.View;

/**
 * The one door between Java and Rust.
 *
 * <p>Every {@code native} method here is registered by the Rust library's
 * {@code JNI_OnLoad} ({@code rustnative_android::export_main!}); every call
 * into Rust happens on the main thread, except {@link #nativeRunTests},
 * which the instrumentation thread makes. Rust calls the static helpers
 * below — and those of {@link RnViews}, {@link RnStyle}, {@link RnMeasure},
 * and {@link RnServices} — through JNI.
 */
public final class RnBridge {
    private RnBridge() {}

    /** The manifest meta-data naming the library to load. */
    static final String LIBRARY_META = "dev.rustnative.library";

    private static boolean loaded;
    private static Handler main;

    /** Loads the application's Rust library, once per process. */
    public static synchronized void load(Context context) {
        if (loaded) {
            return;
        }
        String library = "main";
        try {
            ApplicationInfo info = context.getPackageManager()
                .getApplicationInfo(context.getPackageName(), PackageManager.GET_META_DATA);
            if (info.metaData != null && info.metaData.getString(LIBRARY_META) != null) {
                library = info.metaData.getString(LIBRARY_META);
            }
        } catch (PackageManager.NameNotFoundException ignored) {
            // Our own package is always found.
        }
        System.loadLibrary(library);
        main = new Handler(Looper.getMainLooper());
        loaded = true;
        RnServices.init(context);
        nativeInit(context.getApplicationContext());
        RnPlatform.follow(context.getApplicationContext(), main);
        // A controller's slot is free again when it goes (gamepad.rs), and
        // each device may bring a capability or take it along.
        ((InputManager) context.getSystemService(Context.INPUT_SERVICE))
            .registerInputDeviceListener(new InputManager.InputDeviceListener() {
                @Override
                public void onInputDeviceAdded(int device) {
                    nativeHostChanged();
                }

                @Override
                public void onInputDeviceChanged(int device) {
                    nativeHostChanged();
                }

                @Override
                public void onInputDeviceRemoved(int device) {
                    nativeDeviceRemoved(device);
                    nativeHostChanged();
                }
            }, main);
    }

    static Handler main() {
        if (main == null) {
            main = new Handler(Looper.getMainLooper());
        }
        return main;
    }

    // ---- Helpers Rust calls. ----

    /** Milliseconds since this process was created (the startup trace's origin). */
    static long processAgeMillis() {
        return android.os.SystemClock.uptimeMillis() - android.os.Process.getStartUptimeMillis();
    }

    // The activity calls Rust makes go through these, so an activity that
    // only hosts a `RustNativeView` (not an RnActivity) works too.

    /** Attaches {@code activity}, as number {@code window} ({@link RnActivity#window}). */
    static void attach(Activity activity, android.view.View root, long window) {
        if (activity instanceof RnActivity && ((RnActivity) activity).root == root) {
            ((RnActivity) activity).attach(window);
        } else {
            ((RnLayout) root).becomeRoot(window);
            root.requestApplyInsets();
        }
    }

    /** Whether the application handles back (its own activities only). */
    static void setBackHandled(Activity activity, boolean handled) {
        if (activity instanceof RnActivity) {
            ((RnActivity) activity).setBackHandled(handled);
        }
    }

    /**
     * Back, with nothing to go back to: moves the activity's task to the
     * background where that is what the system's back does, or returns
     * false where it ends the window.
     */
    static boolean moveToBack(Activity activity) {
        if (activity instanceof RnActivity && ((RnActivity) activity).closesOnBack) {
            return false;
        }
        activity.moveTaskToBack(true);
        return true;
    }

    /** Ends a window's activity — never a host's that embeds the application. */
    static void finishWindow(Activity activity) {
        if (activity instanceof RnActivity) {
            activity.finish();
        }
    }

    /** A message that does nothing: see {@link #scheduleIdle}. */
    private static final Runnable NOTHING = new Runnable() {
        @Override
        public void run() {}
    };

    /**
     * Runs {@link #nativeIdle} once the main thread has nothing else to do.
     *
     * <p>Adding an idle handler wakes nothing: a looper already blocked in
     * {@code MessageQueue.next()} has counted its idle handlers for this
     * wait and blocks until a message arrives (R1). So an empty message
     * follows, which ends the wait; the next {@code next()} finds the queue
     * empty and runs the handler, after whatever input and frames were
     * already waiting. Returns whether the message was queued: without it
     * a blocked looper never runs the handler, so the caller treats
     * {@code false} as refused (S1).
     */
    static boolean scheduleIdle() {
        Looper.myQueue().addIdleHandler(new MessageQueue.IdleHandler() {
            @Override
            public boolean queueIdle() {
                nativeIdle();
                return false;
            }
        });
        return main.post(NOTHING);
    }

    /** Runs {@link #nativeFrame} at the next display frame. */
    static void requestFrame(final long window) {
        Choreographer.getInstance().postFrameCallback(new Choreographer.FrameCallback() {
            @Override
            public void doFrame(long frameTimeNanos) {
                nativeFrame(window, frameTimeNanos);
            }
        });
    }

    /** Runs {@link #nativeTimer} after {@code delayMillis}. */
    static void schedule(final long token, long delayMillis) {
        main().postDelayed(new Runnable() {
            @Override
            public void run() {
                nativeTimer(token);
            }
        }, delayMillis);
    }

    /** The display density: device pixels per dp. */
    static float density(Context context) {
        return context.getResources().getDisplayMetrics().density;
    }

    /** Milliseconds of uptime: the clock `MotionEvent.getEventTime` uses. */
    static long uptimeMillis() {
        return android.os.SystemClock.uptimeMillis();
    }

    /** Whether {@code activity} is the device suite's activity. */
    static boolean isTestActivity(Activity activity) {
        return activity instanceof RnActivity && ((RnActivity) activity).hostsSuite();
    }

    /** The API level the device runs. */
    static int apiLevel() {
        return android.os.Build.VERSION.SDK_INT;
    }

    /** Starts window {@code window} as a new activity, next to {@code from}. */
    static void openWindow(Activity from, long window, String title) {
        Intent intent = RnWindowActivity.intent(from, window, title);
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_DOCUMENT | Intent.FLAG_ACTIVITY_MULTIPLE_TASK);
        if (from.isInMultiWindowMode()) {
            intent.addFlags(Intent.FLAG_ACTIVITY_LAUNCH_ADJACENT);
        }
        from.startActivity(intent);
    }

    /** Brings the application's launcher activity forward, starting it if need be. */
    static void openLauncher(Context context) {
        Intent intent = context.getPackageManager()
            .getLaunchIntentForPackage(context.getPackageName());
        if (intent == null) {
            intent = new Intent(context, RnActivity.class);
        }
        context.startActivity(intent.addFlags(
            Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP));
    }

    /**
     * Ends the activity of a window the application does not have, its
     * task with it, and opens the application instead.
     */
    static void replaceWithLauncher(Activity activity) {
        openLauncher(activity);
        activity.finishAndRemoveTask();
    }

    // ---- Natives (registered by Rust). ----
    //
    // The {@code window} of each but nativeCreate is the number of the
    // activity that says it ({@link RnActivity#window}).

    /** The process loaded the library. */
    static native void nativeInit(Context application);

    /**
     * An activity was created for the application's window {@code window} (0 for the launcher
     * activity), with {@code root} its content view; {@code told} when
     * what {@code intent} brings was told before ({@link RnIntents#told}).
     */
    static native void nativeCreate(Activity activity, long window, RnLayout root, boolean told,
        Intent intent);

    /** A lifecycle step ({@code Rn.LC_*}), with its argument. */
    static native void nativeLifecycle(long window, int what, int argument);

    /** The window's content area is now {@code width} × {@code height} pixels. */
    static native void nativeResized(long window, int width, int height);

    /**
     * The window's insets changed: system bars, display cutout, IME, and
     * system gesture insets, each as left, top, right, bottom, in pixels.
     */
    static native void nativeInsets(long window, int[] insets);

    /** A view event ({@code Rn.EV_*}) on the view tagged {@code tag}. */
    static native void nativeViewEvent(long window, int tag, int event, long a, long b, String text);

    /**
     * A key event; returns whether the framework took it. {@code aside}: a
     * modifier by itself, or a key of the system's, which is of no text.
     */
    static native boolean nativeKey(long window, int action, int keyCode, int meta, int unicode,
        int repeat, int source, boolean aside);

    /**
     * A pointer event on the window's root, before any view sees it: the
     * action, the index of the pointer it concerns, then per pointer its
     * id, tool type, and x, y, pressure, tilt, orientation (pixels and
     * radians), with the buttons and meta state. Returns whether the
     * framework claims the event.
     */
    static native boolean nativePointer(long window, int action, int actionIndex, int[] ids,
        int[] tools, float[] values, int buttons, int meta, long eventTime);

    /**
     * A game controller's button ({@code axes} null) or axes; returns
     * whether a node took it.
     */
    static native boolean nativeGamepad(long window, int device, int keyCode, int action,
        float[] axes);

    /** A custom text target's input method step ({@link RnTyped}): its number, text, and count. */
    static native void nativeText(long window, int tag, int step, String text, int count);

    /** A back gesture's phase ({@code Rn.BACK_*}); whether an application is there to take it. */
    static native boolean nativeBack(long window, int phase, float progress, int edge);

    /** An intent reached a running activity (a deep link, a share). */
    static native void nativeIntent(long window, Intent intent);

    /**
     * A tap on one of the application's surfaces, from
     * {@link RnSurfaceActivity}: delivered now, or when the application
     * next starts in this process.
     */
    static native void nativeSurface(String surface, String action);

    /**
     * What host content's {@code source} names ({@code Rn.SOURCE_*}), or 0
     * when it may not be loaded (`sources.rs`).
     */
    static native int nativeSource(String source);

    /**
     * What the pins of the request this thread is sending say of
     * {@code host}, which showed a certificate for the key with digest
     * {@code sha256} ({@code Rn.PIN_*}), or 0 when nothing may be sent
     * there (`services/hosts.rs`).
     */
    static native int nativePin(String host, byte[] sha256);

    /** An activity result arrived. */
    static native void nativeActivityResult(int request, int result, Intent data);

    /** A permission request was answered. */
    static native void nativePermissions(int request, String[] permissions, int[] results);

    /** The main thread is idle and idle work was asked for. */
    static native void nativeIdle();

    /** A display frame for window {@code window}. */
    static native void nativeFrame(long window, long frameTimeNanos);

    /** Input device {@code device} went away. */
    static native void nativeDeviceRemoved(int device);

    /** A trait or a capability may be another, with no configuration change (main thread). */
    static native void nativeHostChanged();

    /** A timer Rust scheduled fired. */
    static native void nativeTimer(long token);

    /** Runs background job {@code name}; true asks for it to run again later. */
    static native boolean nativeRunJob(String name);

    /** Runs the device suite (instrumentation thread). */
    static native void nativeRunTests(android.app.Instrumentation instrumentation, String filter);

    /** Runs what the device suite has for the main thread next (main thread). */
    static native void nativeSuiteTask();
}
