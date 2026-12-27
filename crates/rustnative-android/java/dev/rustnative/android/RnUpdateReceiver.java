package dev.rustnative.android;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import java.io.IOException;
import java.util.concurrent.ConcurrentHashMap;

/**
 * An update's sessions with the system's package installer, and what it
 * answers about them ({@code update.rs}, L6-F59): first that the person
 * must confirm, which this shows them, then the outcome, which it hands to
 * the thread waiting in {@link Outcome#await}.
 *
 * <p>Android lets only an application in front start an activity, and says
 * nothing when it refuses. So a confirmation is kept until its outcome is
 * known: shown when an activity is resumed, now or later, and again when
 * it was lost, as when the person leaves for the launcher and comes back
 * through the icon, which ends the installer's dialog without an answer.
 *
 * <p>The receiver is not exported and is named explicitly, so a status can
 * come only from the installer holding the pending intent made here.
 */
public final class RnUpdateReceiver extends BroadcastReceiver {
    /**
     * How long an update waits for the person and the installer, from its
     * commit. Documented by {@code AndroidUpdater::install}.
     */
    static final long WAIT_MILLIS = 10 * 60 * 1000;
    /** How often a waiting update asks whether its session still exists. */
    private static final long CHECK_MILLIS = 5000;
    /**
     * How long an activity the question was shown over is back before the
     * question counts as lost: the dialog's end resumes the activity too,
     * and an answer takes a moment to tell. A refusal ends the session, and
     * an acceptance moves its progress once the installer has read the
     * package again.
     */
    static final long ANSWER_MILLIS = 3000;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final Runnable ASK_AGAIN = RnUpdateReceiver::askAgain;

    /** The sessions someone waits for, and where their outcome goes. */
    private static final ConcurrentHashMap<Integer, Outcome> WAITING = new ConcurrentHashMap<>();

    /** A session's outcome: an error message, or null for success. */
    static final class Outcome {
        final int session;
        private boolean done;
        private String error;
        /** What asks the person, once the installer has said so (main thread). */
        private Intent confirmation;
        /** The session's progress when it did: it moves on once they accept. */
        private float asked;
        /** The task the question was shown in, or -1 (main thread). */
        private int task = -1;

        Outcome(int session) {
            this.session = session;
        }

        synchronized boolean isDone() {
            return done;
        }

        synchronized void set(String message) {
            if (!done) {
                done = true;
                error = message;
                notifyAll();
            }
        }

        /**
         * Waits for the outcome, for at most {@code limit} milliseconds. The
         * session is abandoned when nobody answered in that time, so that an
         * update reported as not installed is not installed later.
         */
        String await(PackageInstaller installer, long limit) throws InterruptedException {
            long deadline = SystemClock.elapsedRealtime() + limit;
            int gone = 0;
            while (true) {
                long left = deadline - SystemClock.elapsedRealtime();
                synchronized (this) {
                    if (!done && left > 0) {
                        wait(Math.min(left, CHECK_MILLIS));
                    }
                    if (done) {
                        return error;
                    }
                }
                if (left <= 0) {
                    abandon(installer, session);
                    return "nobody confirmed the update in time";
                }
                // Twice: an outcome may be on its way from a session that
                // has just ended.
                gone = installer.getSessionInfo(session) == null ? gone + 1 : 0;
                if (gone == 2) {
                    return "the installer ended the update without saying why";
                }
            }
        }
    }

    /**
     * Opens a session that replaces this application, and starts waiting
     * for its outcome. Sessions an earlier process of this application
     * opened end first: whoever asked for them is gone, and no one would
     * hear their outcome.
     */
    static synchronized Outcome open(Context context, PackageInstaller installer)
        throws IOException {
        for (PackageInstaller.SessionInfo earlier : installer.getMySessions()) {
            if (context.getPackageName().equals(earlier.getAppPackageName())
                && !WAITING.containsKey(earlier.getSessionId())) {
                abandon(installer, earlier.getSessionId());
            }
        }
        PackageInstaller.SessionParams params =
            new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setAppPackageName(context.getPackageName());
        return expect(installer.createSession(params));
    }

    /** Starts waiting for {@code session}. */
    static Outcome expect(int session) {
        Outcome outcome = new Outcome(session);
        WAITING.put(session, outcome);
        return outcome;
    }

    /** Stops waiting for {@code session}, with whatever was still to be shown. */
    static void forget(int session) {
        WAITING.remove(session);
    }

    static void abandon(PackageInstaller installer, int session) {
        try {
            installer.abandonSession(session);
        } catch (RuntimeException gone) {
            // It never existed, or it has ended already.
        }
    }

    /** Where the installer reports {@code session}'s status. It fills the status in, so it is mutable. */
    static PendingIntent status(Context context, int session) {
        int mutable = Build.VERSION.SDK_INT >= 31 ? PendingIntent.FLAG_MUTABLE : 0;
        return PendingIntent.getBroadcast(context, session,
            new Intent(context, RnUpdateReceiver.class),
            PendingIntent.FLAG_UPDATE_CURRENT | mutable);
    }

    @Override
    public void onReceive(Context context, Intent intent) {
        int session = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1);
        int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS,
            PackageInstaller.STATUS_FAILURE);
        Outcome outcome = WAITING.get(session);
        if (outcome == null) {
            // Asked for by a process that is gone, or given up on.
            if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                abandon(context.getPackageManager().getPackageInstaller(), session);
            }
            return;
        }
        if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
            PackageInstaller.SessionInfo info =
                context.getPackageManager().getPackageInstaller().getSessionInfo(session);
            outcome.asked = info == null ? 0 : info.getProgress();
            outcome.confirmation = confirmation(intent);
            // A question of its own, also when it is the session's second.
            outcome.task = -1;
            if (outcome.confirmation == null) {
                outcome.set("the installer asked for a confirmation without saying which");
            } else if (RnServices.resumed() != null) {
                show(RnServices.resumed());
            }
            return;
        }
        outcome.set(status == PackageInstaller.STATUS_SUCCESS ? null : describe(status,
            intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE)));
    }

    @SuppressWarnings("deprecation")
    private static Intent confirmation(Intent status) {
        return status.getParcelableExtra(Intent.EXTRA_INTENT);
    }

    /**
     * {@code activity} is resumed (main thread): shows over it what the
     * installer wants confirmed, and looks a moment later whether what was
     * shown before was lost.
     */
    static void show(Activity activity) {
        boolean shown = false;
        for (Outcome outcome : WAITING.values()) {
            if (outcome.confirmation == null || outcome.isDone()) {
                continue;
            }
            if (outcome.task == -1) {
                ask(outcome, activity);
            } else {
                shown = true;
            }
        }
        if (shown) {
            MAIN.removeCallbacks(ASK_AGAIN);
            MAIN.postDelayed(ASK_AGAIN, ANSWER_MILLIS);
        }
    }

    /** Shows each question that was shown and is neither there nor answered (main thread). */
    private static void askAgain() {
        for (Outcome outcome : WAITING.values()) {
            if (outcome.confirmation == null || outcome.task == -1 || outcome.isDone()) {
                continue;
            }
            Activity place = place(outcome.task);
            if (place == null) {
                continue;
            }
            PackageInstaller.SessionInfo info =
                place.getPackageManager().getPackageInstaller().getSessionInfo(outcome.session);
            // Gone, or accepted: its outcome is on its way.
            if (info != null && info.getProgress() <= outcome.asked) {
                ask(outcome, place);
            }
        }
    }

    /**
     * Where a question shown in {@code task} can be shown again, or null.
     * The dialog is in that task, so it is not on the screen when an
     * activity of the task is resumed, or when the task is gone. A resumed
     * activity of another task, beside it, says nothing of it.
     */
    private static Activity place(int task) {
        Activity over = RnServices.resumed(task);
        if (over != null) {
            return over;
        }
        ActivityManager manager = RnServices.context().getSystemService(ActivityManager.class);
        for (ActivityManager.AppTask own : manager.getAppTasks()) {
            if (own.getTaskInfo().id == task) {
                return null;
            }
        }
        return RnServices.resumed();
    }

    private static void ask(Outcome outcome, Activity activity) {
        outcome.task = activity.getTaskId();
        try {
            activity.startActivity(outcome.confirmation);
        } catch (RuntimeException e) {
            outcome.set("the installer's confirmation could not be shown: " + e);
        }
    }

    /** A failed status, in words. */
    static String describe(int status, String message) {
        String reason;
        switch (status) {
            case PackageInstaller.STATUS_FAILURE_ABORTED: reason = "the installation was declined"; break;
            case PackageInstaller.STATUS_FAILURE_BLOCKED: reason = "the device blocked the installation"; break;
            case PackageInstaller.STATUS_FAILURE_CONFLICT: reason = "the package conflicts with the one installed"; break;
            case PackageInstaller.STATUS_FAILURE_INCOMPATIBLE: reason = "the package does not fit this device"; break;
            case PackageInstaller.STATUS_FAILURE_INVALID: reason = "the package is not valid"; break;
            case PackageInstaller.STATUS_FAILURE_STORAGE: reason = "there is not enough storage"; break;
            default: reason = "the installation failed"; break;
        }
        return message == null ? reason : reason + ": " + message;
    }
}
