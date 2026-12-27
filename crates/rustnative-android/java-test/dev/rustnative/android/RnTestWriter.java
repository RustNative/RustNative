package dev.rustnative.android;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;

/**
 * What the suite does in a process of its own: it writes the suite's
 * document, and {@link RnTestProvider} ends it in the middle (L3-F37), or it
 * takes a notification id, and the suite ends it right after (L6-F72). Declared only in a build
 * made with {@code --instrumentation}, as {@code <package>.rn.writer}.
 */
public final class RnTestWriter extends ContentProvider {
    @Override
    public boolean onCreate() {
        RnBridge.load(getContext());
        return true;
    }

    @Override
    public Bundle call(String method, String argument, Bundle extras) {
        if (method.equals("notification")) {
            Bundle taken = new Bundle();
            taken.putInt("id", RnServices.nextNotification());
            taken.putInt("process", android.os.Process.myPid());
            return taken;
        }
        RnBridge.nativeRunJob("rn.suite.write-document");
        return null;
    }

    @Override public String getType(Uri uri) { return null; }
    @Override public Cursor query(Uri uri, String[] columns, String where, String[] with, String order) { return null; }
    @Override public Uri insert(Uri uri, ContentValues values) { return null; }
    @Override public int delete(Uri uri, String where, String[] with) { return 0; }
    @Override public int update(Uri uri, ContentValues values, String where, String[] with) { return 0; }
}
