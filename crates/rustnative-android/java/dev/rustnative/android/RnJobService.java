package dev.rustnative.android;

import android.app.job.JobInfo;
import android.app.job.JobParameters;
import android.app.job.JobScheduler;
import android.app.job.JobService;
import android.content.ComponentName;
import android.content.Context;
import android.os.Build;
import android.os.PersistableBundle;
import android.util.SparseArray;

/**
 * Constrained background work (`AndroidWork`): `JobScheduler` runs a job
 * here once its constraints hold — in a process that may have no activity,
 * so the library is loaded and the job's handler (registered with
 * `export_main!(main, work = …)`) runs on a thread of its own.
 */
public class RnJobService extends JobService {
    static final String NAME = "dev.rustnative.job";

    /** Schedules job {@code name}; an error message, or null. */
    static String schedule(int id, String name, boolean network, boolean charging, long maxDelayMillis) {
        Context context = RnServices.context();
        PersistableBundle extras = new PersistableBundle();
        extras.putString(NAME, name);
        JobInfo.Builder job = new JobInfo.Builder(id, new ComponentName(context, RnJobService.class))
            .setExtras(extras)
            .setRequiredNetworkType(network ? JobInfo.NETWORK_TYPE_ANY : JobInfo.NETWORK_TYPE_NONE)
            .setRequiresCharging(charging);
        if (maxDelayMillis >= 0) {
            job.setOverrideDeadline(maxDelayMillis);
        }
        if (mustWait(Build.VERSION.SDK_INT, network, charging, maxDelayMillis)) {
            job.setMinimumLatency(0);
        }
        JobScheduler scheduler = context.getSystemService(JobScheduler.class);
        if (scheduler == null) {
            return "no job scheduler";
        }
        return scheduler.schedule(job.build()) == JobScheduler.RESULT_SUCCESS ? null
            : "JobScheduler refused the job (too many pending, or invalid constraints)";
    }

    /**
     * Whether Android {@code sdk} refuses the job for waiting for nothing, as
     * it does before 10 ({@code JobInfo.Builder.build}). No time to wait for
     * is something to it.
     */
    static boolean mustWait(int sdk, boolean network, boolean charging, long maxDelayMillis) {
        return sdk < 29 && !network && !charging && maxDelayMillis < 0;
    }

    /** Cancels job {@code id}. */
    static void cancel(int id) {
        JobScheduler scheduler = RnServices.context().getSystemService(JobScheduler.class);
        if (scheduler != null) {
            scheduler.cancel(id);
        }
    }

    /** Whether job {@code id} is waiting to run (tests read it). */
    static boolean pending(int id) {
        JobScheduler scheduler = RnServices.context().getSystemService(JobScheduler.class);
        if (scheduler == null) {
            throw new IllegalStateException("no job scheduler");
        }
        return scheduler.getPendingJob(id) != null;
    }

    /** The last run of each job that has not ended yet, by the job's id. */
    private static final SparseArray<Run> RUNS = new SparseArray<>();

    /** One run of a job, on a thread of its own. */
    private static final class Run extends Thread {
        private final RnJobService service;
        private final JobParameters parameters;
        /** The run before this one, while that may still be at work. */
        private Run before;
        volatile boolean stopped;

        Run(RnJobService service, JobParameters parameters, Run before) {
            super("rustnative-job");
            this.service = service;
            this.parameters = parameters;
            this.before = before;
        }

        @Override
        public void run() {
            // A handler that was told to stop may take its time: the same
            // work is not done twice at once.
            while (before != null) {
                try {
                    before.join();
                    before = null;
                } catch (InterruptedException e) {
                    // Nobody interrupts it but a handler's own doing: wait on.
                }
            }
            if (!stopped) {
                String name = parameters.getExtras().getString(NAME);
                boolean again = RnBridge.nativeRunJob(name == null ? "" : name);
                if (!stopped) {
                    service.jobFinished(parameters, again);
                }
            }
            synchronized (RUNS) {
                if (RUNS.get(parameters.getJobId()) == this) {
                    RUNS.remove(parameters.getJobId());
                }
            }
        }
    }

    /** Whether Android has stopped the job whose handler runs on this thread. */
    static boolean stopped() {
        Thread thread = Thread.currentThread();
        return thread instanceof Run && ((Run) thread).stopped;
    }

    @Override
    public boolean onStartJob(JobParameters parameters) {
        RnBridge.load(this);
        synchronized (RUNS) {
            Run run = new Run(this, parameters, RUNS.get(parameters.getJobId()));
            RUNS.put(parameters.getJobId(), run);
            run.start();
        }
        return true;
    }

    @Override
    public boolean onStopJob(JobParameters parameters) {
        synchronized (RUNS) {
            Run run = RUNS.get(parameters.getJobId());
            if (run != null) {
                run.stopped = true;
            }
        }
        // The constraints stopped holding: run it again once they hold.
        return true;
    }
}
