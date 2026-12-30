package dev.rustnative.android;

import android.app.Activity;
import android.os.Bundle;

/**
 * An activity that is not Rust Native's, as an application has that shows a
 * {@link RustNativeView}: it tells nobody what Android answers to it, and is
 * made anew when the device turns. Declared, as {@link RnTestActivity} is,
 * only in a build made with `--instrumentation`.
 */
public class RnTestHost extends Activity {
    /** The last one made, how many there were, and whether that one is in front. */
    static RnTestHost last;
    static int made;
    boolean resumed;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        last = this;
        made++;
    }

    @Override
    protected void onResume() {
        super.onResume();
        resumed = true;
    }

    @Override
    protected void onPause() {
        super.onPause();
        resumed = false;
    }
}
