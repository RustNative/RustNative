package dev.rustnative.android;

import android.content.Context;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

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
     * type, ...]} for a share it takes ({@link #takes}), or {@code [""]}.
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
            Context context = RnServices.context();
            // First, and it throws: extras nobody can read are no empty share.
            CharSequence text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT);
            List<String> documents = RnDocuments.shared(context, intent);
            if (!takes(context, intent, documents)) {
                return new String[] {""};
            }
            List<String> out = new ArrayList<>();
            out.add("send");
            out.add(text == null ? null : text.toString());
            out.add(intent.getStringExtra(Intent.EXTRA_SUBJECT));
            out.addAll(documents);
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
     * Whether the manifest says that the application takes the share {@code
     * intent}, as {@link #declares} asks of an address: {@code share-types}
     * is an intent filter. The sender names one type for all of it, and each
     * document has its own: both have to be declared, so the narrower counts.
     * Of {@code documents} (URI, type, ...) the others are left out, and what
     * brought no other brings nothing. Text without a document is plain text,
     * unless the sender names another kind of text.
     */
    private static boolean takes(Context context, Intent intent, List<String> documents) {
        String type = Intent.normalizeMimeType(intent.getType());
        if (type == null || !takes(context, intent, type)) {
            return false;
        }
        if (documents.isEmpty()) {
            return type.startsWith("text/") && type.indexOf('*') < 0
                || takes(context, intent, "text/plain");
        }
        Map<String, Boolean> taken = new HashMap<>();
        for (int i = documents.size() - 2; i >= 0; i -= 2) {
            String own = Intent.normalizeMimeType(documents.get(i + 1));
            if (!taken.containsKey(own)) {
                taken.put(own, takes(context, intent, own));
            }
            if (!taken.get(own)) {
                documents.subList(i, i + 2).clear();
            }
        }
        return !documents.isEmpty();
    }

    /** Whether a share of {@code type} is declared, for the action of {@code intent}. */
    private static boolean takes(Context context, Intent intent, String type) {
        Intent share = new Intent(intent.getAction()).setType(type)
            .setPackage(context.getPackageName());
        return !context.getPackageManager().queryIntentActivities(share, 0).isEmpty();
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
