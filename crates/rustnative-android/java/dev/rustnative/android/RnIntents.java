package dev.rustnative.android;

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
     * {@code ["view", url]}, {@code ["send", text, subject, uri, type, uri,
     * type, ...]}, or {@code [""]}.
     */
    static String[] describe(Intent intent) {
        if (intent == null) {
            return new String[] {""};
        }
        String action = intent.getAction();
        if (Intent.ACTION_VIEW.equals(action) && intent.getData() != null) {
            return new String[] {"view", intent.getData().toString()};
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
