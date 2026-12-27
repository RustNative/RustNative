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

    @Override
    boolean hostsSuite() {
        return true;
    }

    /** One application's end is not the suite's: the next test needs the activity. */
    @Override
    public void finish() {}

    /** The suite is over. */
    void end() {
        super.finish();
    }
}
