package dev.rustnative.android;

import android.app.Activity;
import android.app.Application;
import android.content.Context;
import android.content.ContextWrapper;
import android.os.Bundle;
import android.os.Parcelable;
import android.util.AttributeSet;

/**
 * A Rust Native application's primary window inside an existing Android
 * application (embedding inward, Milestone 40): put it in a layout, or
 * create it in code, in any activity. When it is attached the library is
 * loaded and its exported {@code main} runs, and {@code AndroidPlatform::run}
 * realizes the application into this view instead of an activity of its
 * own. The host activity's lifecycle drives the application's.
 *
 * <pre>
 * &lt;dev.rustnative.android.RustNativeView
 *     android:layout_width="match_parent"
 *     android:layout_height="match_parent" /&gt;
 * </pre>
 *
 * The host keeps its own back handling, menus, and title; the embedded
 * application ends when the host activity finishes.
 */
public class RustNativeView extends RnLayout {
    /** The id of a view its host gave none: without one Android saves no state of it. */
    private static final int ID = 0x524E56;

    private boolean started;
    /** Whether the application was told what the host's intent brings. */
    boolean told;

    public RustNativeView(Context context) {
        super(context);
        setId(ID);
    }

    public RustNativeView(Context context, AttributeSet attributes) {
        super(context);
        setId(attributes == null ? ID : attributes.getIdAttributeResourceValue(ID));
    }

    @Override
    protected Parcelable onSaveInstanceState() {
        Bundle state = new Bundle();
        state.putParcelable("view", super.onSaveInstanceState());
        state.putBoolean("told", told);
        return state;
    }

    @Override
    protected void onRestoreInstanceState(Parcelable state) {
        if (state instanceof Bundle) {
            told = ((Bundle) state).getBoolean("told");
            super.onRestoreInstanceState(((Bundle) state).getParcelable("view"));
        } else {
            super.onRestoreInstanceState(state);
        }
    }

    static Activity activityOf(Context context) {
        while (context instanceof ContextWrapper) {
            if (context instanceof Activity) {
                return (Activity) context;
            }
            context = ((ContextWrapper) context).getBaseContext();
        }
        return null;
    }

    @Override
    protected void onAttachedToWindow() {
        super.onAttachedToWindow();
        if (started) {
            return;
        }
        final Activity activity = activityOf(getContext());
        if (activity == null) {
            throw new IllegalStateException("a RustNativeView needs an Activity's context");
        }
        started = true;
        RnBridge.load(activity);
        activity.getApplication().registerActivityLifecycleCallbacks(new Lifecycle(activity));
        boolean before = RnIntents.told(activity.getIntent(), told);
        told = true;
        RnBridge.nativeCreate(activity, 0, this, before, activity.getIntent());
    }

    /** Forwards the host activity's lifecycle to the embedded window. */
    private final class Lifecycle implements Application.ActivityLifecycleCallbacks {
        private final Activity host;

        Lifecycle(Activity host) {
            this.host = host;
        }

        private void step(Activity activity, int what) {
            if (activity == host) {
                RnBridge.nativeLifecycle(window, what, 0);
            }
        }

        @Override public void onActivityCreated(Activity activity, Bundle saved) {}
        @Override public void onActivityStarted(Activity activity) { step(activity, Rn.LC_START); }
        @Override public void onActivityResumed(Activity activity) { step(activity, Rn.LC_RESUME); }
        @Override public void onActivityPaused(Activity activity) { step(activity, Rn.LC_PAUSE); }
        @Override public void onActivityStopped(Activity activity) { step(activity, Rn.LC_STOP); }
        @Override public void onActivitySaveInstanceState(Activity activity, Bundle out) {
            step(activity, Rn.LC_SAVE);
        }
        @Override public void onActivityDestroyed(Activity activity) {
            if (activity == host) {
                RnBridge.nativeLifecycle(window, activity.isFinishing() && !activity.isChangingConfigurations()
                    ? Rn.LC_DESTROY_FINISHING : Rn.LC_DESTROY, 0);
                activity.getApplication().unregisterActivityLifecycleCallbacks(this);
            }
        }
    }
}
