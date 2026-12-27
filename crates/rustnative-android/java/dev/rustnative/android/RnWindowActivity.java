package dev.rustnative.android;

import android.content.Context;
import android.content.Intent;
import java.util.UUID;

/**
 * A window the application opened beyond its primary one: the same
 * activity, declared separately so each window gets a task of its own
 * (`documentLaunchMode`) without changing the launcher's. It is not
 * exported, and it alone reads which window an intent names (L6-F57).
 */
public class RnWindowActivity extends RnActivity {
    private static final String EXTRA_WINDOW = "dev.rustnative.window";
    private static final String EXTRA_TITLE = "dev.rustnative.title";
    private static final String EXTRA_RUN = "dev.rustnative.run";
    /**
     * This process. Window numbers begin again in the next one, whose
     * windows a task kept from this one must not be taken for (L6-F68).
     */
    private static final String RUN = UUID.randomUUID().toString();
    /** A number no window has. */
    private static final long NO_WINDOW = Long.MAX_VALUE;

    /** The intent opening window {@code window}. */
    static Intent intent(Context context, long window, String title) {
        return new Intent(context, RnWindowActivity.class)
            .putExtra(EXTRA_RUN, RUN)
            .putExtra(EXTRA_WINDOW, window)
            .putExtra(EXTRA_TITLE, title);
    }

    @Override
    long requestedWindow() {
        return RUN.equals(getIntent().getStringExtra(EXTRA_RUN))
            ? getIntent().getLongExtra(EXTRA_WINDOW, NO_WINDOW) : NO_WINDOW;
    }

    @Override
    String requestedTitle() {
        return getIntent().getStringExtra(EXTRA_TITLE);
    }
}
