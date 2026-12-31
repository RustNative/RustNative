package dev.rustnative.android;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.net.Uri;
import android.os.Binder;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.io.IOException;

/**
 * This application's own documents, which no other application may name in
 * what it shares (L6-F58), and one that fails as it is told to while it is
 * written (L3-F37). Declared only in a build made with
 * {@code --instrumentation}, as {@code <package>.rn.test}.
 */
public final class RnTestProvider extends ContentProvider {
    /** What becomes of a write: {@code cut}, {@code die}, {@code refuse}, or {@code unreadable}. */
    private static String fault = "";
    private static int times;
    private static int after;
    private static Thread taking;

    /**
     * The next {@code times} writes to the document take {@code after} bytes.
     * Then the provider fails ({@code cut}), or the process that writes is
     * ended ({@code die}). {@code refuse}: neither read nor written.
     * {@code unreadable}: written as ever, and not read.
     */
    static synchronized void fault(String fault, int times, int after) {
        RnTestProvider.fault = fault;
        RnTestProvider.times = times;
        RnTestProvider.after = after;
    }

    private static synchronized String nextFault() {
        return times-- > 0 && !fault.equals("unreadable") ? fault : "";
    }

    /** The suite's one document, a file it reads itself. */
    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        final File file = new File(getContext().getCacheDir(), "suite-document");
        final int caller = Binder.getCallingPid();
        final Thread before;
        synchronized (RnTestProvider.class) {
            before = taking;
            boolean closed = fault.equals("refuse")
                || fault.equals("unreadable") && !mode.contains("w");
            if (times > 0 && closed) {
                throw new SecurityException("the grant is gone");
            }
        }
        try {
            // What the last write sent is in the file before it is read.
            if (before != null) {
                before.join();
            }
            if (!mode.contains("w")) {
                return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY);
            }
            final String how = nextFault();
            final int most = how.isEmpty() ? Integer.MAX_VALUE : after;
            final ParcelFileDescriptor[] pipe = ParcelFileDescriptor.createReliablePipe();
            Thread thread = new Thread(new Runnable() {
                @Override
                public void run() {
                    take(pipe[0], file, most, how, caller);
                }
            }, "suite-document");
            synchronized (RnTestProvider.class) {
                taking = thread;
            }
            thread.start();
            return pipe[1];
        } catch (InterruptedException | IOException failed) {
            throw new FileNotFoundException(failed.toString());
        }
    }

    private static void take(ParcelFileDescriptor pipe, File file, int most, String how, int caller) {
        try (FileOutputStream out = new FileOutputStream(file)) {
            // Not closed: the pipe is, with an error or without.
            FileInputStream in = new FileInputStream(pipe.getFileDescriptor());
            byte[] buffer = new byte[4096];
            int left = most;
            while (left > 0) {
                int read = in.read(buffer, 0, Math.min(buffer.length, left));
                if (read < 0) {
                    break;
                }
                out.write(buffer, 0, read);
                left -= read;
            }
            if (how.equals("die")) {
                Process.killProcess(caller);
            }
            if (how.isEmpty()) {
                pipe.close();
            } else {
                pipe.closeWithError("the provider failed");
            }
        } catch (IOException failed) {
            throw new IllegalStateException(failed);
        }
    }

    @Override public boolean onCreate() { return true; }
    @Override public String getType(Uri uri) { return "image/png"; }
    @Override public Cursor query(Uri uri, String[] columns, String where, String[] with, String order) { return null; }
    @Override public Uri insert(Uri uri, ContentValues values) { return null; }
    @Override public int delete(Uri uri, String where, String[] with) { return 0; }
    @Override public int update(Uri uri, ContentValues values, String where, String[] with) { return 0; }
}
