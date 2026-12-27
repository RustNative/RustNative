package dev.rustnative.android;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;

/**
 * Where a tap on one of the application's surfaces — a notification, a
 * widget, a tile, a launcher shortcut — arrives (L6-F57).
 *
 * <p>The activity is not exported, so only the application itself, the
 * system on its behalf, and a holder of a {@link PendingIntent} the
 * application made can start it; the exported {@link RnActivity} reads no
 * surface action from any intent. It shows nothing: it hands the action to
 * Rust, brings the application forward, and finishes.
 *
 * <p>The surface and the action are the intent's data, so two taps that
 * mean different things are different intents to the system
 * ({@link Intent#filterEquals}) and never share a pending intent (L6-F72).
 */
public final class RnSurfaceActivity extends Activity {
    private static final String SURFACE = "surface";
    private static final String ACTION = "action";

    /** The intent a tap on {@code surface} choosing {@code action} sends. */
    static Intent intent(Context context, String surface, String action) {
        Uri data = new Uri.Builder().scheme("rustnative-surface").authority("tap")
            .appendQueryParameter(SURFACE, surface)
            .appendQueryParameter(ACTION, action)
            .build();
        return new Intent(Intent.ACTION_VIEW, data, context, RnSurfaceActivity.class)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
    }

    /** {@link #intent} as a pending intent; equal arguments give the same one. */
    static PendingIntent pending(Context context, String surface, String action) {
        return PendingIntent.getActivity(context, 0, intent(context, surface, action),
            PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
    }

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        RnBridge.load(this);
        Uri data = getIntent().getData();
        String surface = data == null ? null : data.getQueryParameter(SURFACE);
        String action = data == null ? null : data.getQueryParameter(ACTION);
        if (surface != null && action != null) {
            RnBridge.nativeSurface(surface, action);
        }
        RnBridge.openLauncher(this);
        // `Theme.NoDisplay` requires it before the activity resumes.
        finish();
    }
}
