package dev.rustnative.android;

import android.content.ClipData;
import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ProviderInfo;
import android.content.res.AssetFileDescriptor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.system.Os;
import android.system.OsConstants;
import java.io.FileInputStream;
import java.io.FileOutputStream;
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

    /** The document's own type, as its provider answers; else {@code declared}: one of them that is no pattern. */
    static String typeOf(Context context, Uri document, String declared) {
        String type = null;
        try {
            type = context.getContentResolver().getType(document);
        } catch (RuntimeException refused) {
            // The provider is gone or refuses: the sender's word is what is left.
        }
        if (type != null && type.indexOf('*') < 0) {
            return type;
        }
        return declared == null || declared.indexOf('*') >= 0 ? UNKNOWN : declared;
    }

    /**
     * The documents a share carries, as URI and type pairs. Another
     * application wrote the extra: what is no URI there is no document.
     */
    @SuppressWarnings("deprecation")
    static List<String> shared(Context context, Intent intent) {
        List<Object> streams = new ArrayList<>();
        ClipData clip = intent.getClipData();
        if (clip != null) {
            for (int i = 0; i < clip.getItemCount(); i++) {
                streams.add(clip.getItemAt(i).getUri());
            }
        } else {
            try {
                if (Intent.ACTION_SEND_MULTIPLE.equals(intent.getAction())) {
                    // A list of anything, whatever its type parameter says.
                    List<?> several = intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
                    if (several != null) {
                        streams.addAll(several);
                    }
                } else {
                    streams.add(intent.<android.os.Parcelable>getParcelableExtra(Intent.EXTRA_STREAM));
                }
            } catch (RuntimeException unreadable) {
                // Of a class this application does not have: no document.
            }
        }
        List<String> out = new ArrayList<>();
        for (Object stream : streams) {
            Uri document = stream instanceof Uri ? foreign(context, (Uri) stream) : null;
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
                CharSequence words = null;
                try {
                    words = item.coerceToText(context);
                } catch (RuntimeException unreadable) {
                    // An intent with extras this application cannot read.
                }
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

    /** What {@link #copyOut} starts with when the document was not opened at all. */
    static final String CLOSED = "closed: ";

    /**
     * Copies {@code document}, one that {@link #named} let through, into
     * {@code file} and flushes it; an error message, or null.
     */
    static String copyOut(Context context, Uri document, String file) {
        InputStream opened;
        try {
            opened = context.getContentResolver().openInputStream(document);
        } catch (Exception refused) {
            return CLOSED + refused;
        }
        if (opened == null) {
            return CLOSED + "the provider refused to open " + document;
        }
        try (InputStream in = opened; FileOutputStream out = new FileOutputStream(file)) {
            copy(in, out);
            out.getFD().sync();
            return null;
        } catch (Exception failed) {
            return failed.toString();
        }
    }

    /**
     * Replaces {@code document}, one that {@link #named} let through, with
     * {@code file}; an error message, or null.
     */
    static String copyIn(Context context, Uri document, String file) {
        try (InputStream in = new FileInputStream(file);
             AssetFileDescriptor opened =
                 context.getContentResolver().openAssetFileDescriptor(document, "wt")) {
            if (opened == null) {
                return "the provider refused to open " + document;
            }
            ParcelFileDescriptor descriptor = opened.getParcelFileDescriptor();
            try (OutputStream out = opened.createOutputStream()) {
                copy(in, out);
                if (OsConstants.S_ISREG(Os.fstat(descriptor.getFileDescriptor()).st_mode)) {
                    descriptor.getFileDescriptor().sync();
                } else if (descriptor.canDetectErrors()) {
                    // What a provider at the other end of a pipe has said so far.
                    descriptor.checkError();
                }
            }
            return null;
        } catch (Exception failed) {
            return failed.toString();
        }
    }

    private static void copy(InputStream in, OutputStream out) throws IOException {
        byte[] buffer = new byte[64 * 1024];
        for (int read = in.read(buffer); read >= 0; read = in.read(buffer)) {
            out.write(buffer, 0, read);
        }
        out.flush();
    }

    /** The document {@code uri} names, when it is another application's. */
    static Uri named(Context context, String uri) throws IOException {
        Uri document = foreign(context, Uri.parse(uri));
        if (document == null) {
            throw new IOException(uri + " is not another application's document");
        }
        return document;
    }
}
