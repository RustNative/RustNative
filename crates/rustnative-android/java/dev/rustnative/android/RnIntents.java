package dev.rustnative.android;

import android.content.Context;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import java.util.ArrayList;
import java.util.List;

/**
 * Reads what an intent brings the application ({@code intents.rs}): a deep
 * link or shared content. Any application can send one, so nothing here
 * trusts the intent to come from the application itself: a tap on one of
 * its surfaces arrives through {@link RnSurfaceActivity}.
 */
final class RnIntents {
    private RnIntents() {}

    /**
     * {@code ["view", url]} for an address the application opens
     * ({@link #declares}), {@code ["send", text, subject, uri, type, uri,
     * type, ...]}, or {@code [""]}.
     */
    static String[] describe(Intent intent) {
        if (intent == null) {
            return new String[] {""};
        }
        String action = intent.getAction();
        if (Intent.ACTION_VIEW.equals(action)) {
            return intent.getData() != null && declares(RnServices.context(), intent)
                ? new String[] {"view", intent.getData().toString()} : new String[] {""};
        }
        if (Intent.ACTION_SEND.equals(action) || Intent.ACTION_SEND_MULTIPLE.equals(action)) {
            List<String> out = new ArrayList<>();
            out.add("send");
            CharSequence text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT);
            out.add(text == null ? null : text.toString());
            out.add(intent.getStringExtra(Intent.EXTRA_SUBJECT));
            out.addAll(RnDocuments.shared(RnServices.context(), intent));
            return out.toArray(new String[0]);
        }
        return new String[] {""};
    }

    /**
     * Whether the manifest says that the application opens the address of
     * {@code intent}: {@code url-schemes} is an intent filter for each. An
     * intent that names the activity reaches it past every filter, before
     * Android 13 from any application, so what is declared is asked for here.
     */
    static boolean declares(Context context, Intent intent) {
        String type = intent.getType();
        if (type == null && "content".equals(intent.getScheme())) {
            // Or Android asks the application that serves it, on this thread.
            type = "*/*";
        }
        Intent address = new Intent(Intent.ACTION_VIEW).setDataAndType(intent.getData(), type)
            .setPackage(context.getPackageName());
        return !context.getPackageManager().queryIntentActivities(address, 0).isEmpty();
    }

    /**
     * Whether what {@code intent} brings was told before. An activity keeps
     * the last one for as long as it is there: made anew, from the state it
     * saved ({@code restored}), it has it again, and so has one the person
     * opens from Recents, days later and in another process.
     */
    static boolean told(Intent intent, boolean restored) {
        return restored || (intent != null
            && (intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0);
    }

    /**
     * Whether the launch asked for inspection (`rustnative run android
     * --inspect`) of an application that may be inspected. The launcher
     * activity is exported, so any application can add the extra; an
     * application built for release never listens (L6-F39).
     */
    static boolean inspect(Intent intent) {
        return inspects(RnServices.context().getApplicationInfo().flags, intent);
    }

    /** {@link #inspect} for an application with these {@code ApplicationInfo} flags. */
    static boolean inspects(int flags, Intent intent) {
        return (flags & ApplicationInfo.FLAG_DEBUGGABLE) != 0 && intent != null
            && intent.hasExtra("dev.rustnative.inspect");
    }
}
