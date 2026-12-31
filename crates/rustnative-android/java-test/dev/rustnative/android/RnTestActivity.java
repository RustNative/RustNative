package dev.rustnative.android;

/**
 * The device suite's activity: the same as {@link RnActivity}, but Rust
 * hands it to the suite instead of starting the application in it. Its
 * source is copied only into a build made with `--instrumentation`.
 */
public class RnTestActivity extends RnActivity {
    /** Whether a touch has reached the window. */
    volatile boolean touched;

    @Override
    public boolean dispatchTouchEvent(android.view.MotionEvent event) {
        touched = true;
        return super.dispatchTouchEvent(event);
    }

    /** Whether other activities are refused, as Android does to an application nobody sees. */
    boolean refusing;

    @Override
    public void startActivity(android.content.Intent intent) {
        if (!refusing) {
            super.startActivity(intent);
        }
    }

    /** Resources as on another display, or null. */
    private android.content.res.Resources elsewhere;

    /** Puts the activity on a display {@code times} as dense, as far as it can tell (1: back). */
    void onDisplay(float times) {
        elsewhere = null;
        if (times != 1) {
            android.content.res.Configuration other =
                new android.content.res.Configuration(getResources().getConfiguration());
            other.densityDpi = Math.round(other.densityDpi * times);
            elsewhere = createConfigurationContext(other).getResources();
        }
    }

    @Override
    public android.content.res.Resources getResources() {
        return elsewhere == null ? super.getResources() : elsewhere;
    }

    @Override
    boolean hostsSuite() {
        return true;
    }

    /** One application's end is not the suite's: the next test needs the activity. */
    @Override
    public void finish() {
        finishes++;
    }

    private int finishes;

    /** How often an application has asked the activity to finish. */
    int finishes() {
        return finishes;
    }

    /** The suite is over. */
    void end() {
        super.finish();
    }
}
