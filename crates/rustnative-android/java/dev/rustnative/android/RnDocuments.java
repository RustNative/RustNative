package dev.rustnative.android;

import android.content.ClipData;
import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ProviderInfo;
import android.net.Uri;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.List;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * The one door for a URI another application handed over: shared, dropped,
 * chosen in the system's picker, or opened by name (L6-F58).
 *
 * <p>The application reads such a URI with its own rights, so a sender
 * could name one of the application's own files and have them read back or
 * overwritten. {@link #foreign} accepts only a {@code content:} URI whose
 * provider belongs to another package; every other method here goes through
 * it, and no other class opens a URI.
 */
final class RnDocuments {
    private RnDocuments() {}

    /** The type of a document nobody named one for. */
    private static final String UNKNOWN = "application/octet-stream";

    /** {@code uri} when it is another application's document, else null. */
    static Uri foreign(Context context, Uri uri) {
        if (uri == null || !ContentResolver.SCHEME_CONTENT.equals(uri.getScheme())) {
            return null;
        }
        String authority = uri.getAuthority();
        if (authority == null) {
            return null;
        }
        // `content://10@authority/…` names the provider in another profile.
        authority = authority.substring(authority.lastIndexOf('@') + 1);
        if (authority.isEmpty()) {
            return null;
        }
        // Null is a package this one cannot see: never its own.
        ProviderInfo provider = context.getPackageManager().resolveContentProvider(authority, 0);
        return provider != null && context.getPackageName().equals(provider.packageName)
            ? null : uri;
    }

    /** The document's own type, as its provider answers; else {@code declared} when concrete. */
    static String typeOf(Context context, Uri document, String declared) {
        String type = null;
        try {
            type = context.getContentResolver().getType(document);
        } catch (RuntimeException refused) {
            // The provider is gone or refuses: the sender's word is what is left.
        }
        if (type != null) {
            return type;
        }
        return declared == null || declared.indexOf('*') >= 0 ? UNKNOWN : declared;
    }

    /** The documents a share carries, as URI and type pairs. */
    @SuppressWarnings("deprecation")
    static List<String> shared(Context context, Intent intent) {
        List<Uri> uris = new ArrayList<>();
        ClipData clip = intent.getClipData();
        if (clip != null) {
            for (int i = 0; i < clip.getItemCount(); i++) {
                uris.add(clip.getItemAt(i).getUri());
            }
        } else if (Intent.ACTION_SEND_MULTIPLE.equals(intent.getAction())) {
            ArrayList<Uri> streams = intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
            if (streams != null) {
                uris.addAll(streams);
            }
        } else {
            uris.add((Uri) intent.getParcelableExtra(Intent.EXTRA_STREAM));
        }
        List<String> out = new ArrayList<>();
        for (Uri uri : uris) {
            Uri document = foreign(context, uri);
            if (document != null) {
                out.add(document.toString());
                out.add(typeOf(context, document, intent.getType()));
            }
        }
        return out;
    }

    /**
     * A clip item as text. {@code coerceToText} opens the item's URI, so an
     * item naming one of the application's own is only its own text.
     */
    static CharSequence textOf(Context context, ClipData.Item item) {
        return item.getUri() != null && foreign(context, item.getUri()) == null
            ? item.getText() : item.coerceToText(context);
    }

    /**
     * What a drop carries, as the JSON object {@code drag.rs} reads:
     * {@code text}, and {@code documents}, the URIs of the other
     * application's documents.
     */
    static String dropped(Context context, ClipData clip) {
        StringBuilder text = new StringBuilder();
        JSONArray documents = new JSONArray();
        for (int i = 0; clip != null && i < clip.getItemCount(); i++) {
            ClipData.Item item = clip.getItemAt(i);
            Uri document = foreign(context, item.getUri());
            if (document != null) {
                documents.put(document.toString());
            } else if (item.getUri() == null) {
                CharSequence words = item.coerceToText(context);
                text.append(words == null ? "" : words);
            }
        }
        try {
            return new JSONObject().put("text", text.toString()).put("documents", documents)
                .toString();
        } catch (JSONException impossible) {
            // `put` refuses only a null name or a number that is not finite.
            throw new IllegalStateException(impossible);
        }
    }

    /** A document's bytes, or null. */
    static byte[] read(Context context, String uri) {
        try (InputStream in = context.getContentResolver().openInputStream(named(context, uri))) {
            return in == null ? null : RnServices.drain(in);
        } catch (Exception e) {
            return null;
        }
    }

    /** Replaces a document's contents; an error message, or null. */
    static String write(Context context, String uri, byte[] bytes) {
        try (OutputStream out =
                 context.getContentResolver().openOutputStream(named(context, uri), "wt")) {
            if (out == null) {
                return "the provider refused to open " + uri;
            }
            out.write(bytes);
            return null;
        } catch (Exception e) {
            return e.toString();
        }
    }

    private static Uri named(Context context, String uri) throws IOException {
        Uri document = foreign(context, Uri.parse(uri));
        if (document == null) {
            throw new IOException(uri + " is not another application's document");
        }
        return document;
    }
}
