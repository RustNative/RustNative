package dev.rustnative.android;

import android.app.Activity;
import android.content.Intent;
import android.content.res.Configuration;
import android.os.Build;
import android.os.Bundle;
import android.view.KeyEvent;
import android.view.Menu;
import android.view.MenuItem;
import android.window.BackEvent;
import android.window.OnBackAnimationCallback;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

/**
 * One window of a Rust Native application.
 *
 * <p>The launcher activity is window 0 until Rust names it (the primary
 * window); another window opens as an {@link RnWindowActivity}, which is not
 * exported and names its window. This one is exported, so it reads nothing
 * from its intent but what any application may send ({@link RnIntents}). The
 * activity owns nothing of the
 * application: it forwards its lifecycle, input, and results to Rust, and
 * hosts the {@link RnLayout} Rust realizes the window's tree into. The
 * application outlives it — a configuration change is handled in place, and
 * an activity the system recreates reattaches to the same application.
 */
public class RnActivity extends Activity {
    /**
     * The number Rust gave this activity when it attached it to a window,
     * and hears it by (0: not attached). No other activity of the process
     * ever has it, so what this one says late, once Rust let it go, reaches
     * no window and no application that came after (`registry.rs`).
     */
    long window;
    RnLayout root;
    private boolean backHandled;
    /**
     * Whether the system's own back would finish this activity. It then
     * comes to Rust instead, which asks the window's components first
     * (L6-F38). The launcher's activity is only moved to the background,
     * from API 31.
     */
    boolean closesOnBack;
    /** What the system calls when back is invoked, from API 33 (null: its own back). */
    Object backCallback;
    /** The options menu Rust describes, as parallel arrays (`RnMenus`). */
    RnMenus.Model menu;

    /** The window this activity shows: the primary one. */
    long requestedWindow() {
        return 0;
    }

    /** The title of the window, or null for the application's own. */
    String requestedTitle() {
        return null;
    }

    /** Whether Rust hands this activity to the device suite. */
    boolean hostsSuite() {
        return false;
    }

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        RnBridge.load(this);
        long requested = requestedWindow();
        closesOnBack = Build.VERSION.SDK_INT < 31 || requested != 0
            || !getIntent().hasCategory(Intent.CATEGORY_LAUNCHER);
        syncBack();
        String title = requestedTitle();
        if (title != null) {
            setTitle(title);
        }
        // Edge to edge: the framework places content clear of the system
        // bars and cutouts itself, from the insets (`SAFE_AREA`).
        if (Build.VERSION.SDK_INT >= 30) {
            getWindow().setDecorFitsSystemWindows(false);
        } else {
            getWindow().getDecorView().setSystemUiVisibility(
                android.view.View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                    | android.view.View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                    | android.view.View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN);
        }
        if (Build.VERSION.SDK_INT >= 28) {
            getWindow().getAttributes().layoutInDisplayCutoutMode =
                android.view.WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
        }
        root = new RnLayout(this);
        setContentView(root);
        RnBridge.nativeCreate(this, requested, root,
            RnIntents.told(getIntent(), saved != null), getIntent());
    }

    /** Rust attached this activity to its window, as number {@code window}. */
    void attach(long window) {
        this.window = window;
        root.becomeRoot(window);
        root.requestApplyInsets();
    }

    @Override
    protected void onStart() {
        super.onStart();
        RnBridge.nativeLifecycle(window, Rn.LC_START, 0);
    }

    @Override
    protected void onResume() {
        super.onResume();
        RnBridge.nativeLifecycle(window, Rn.LC_RESUME, 0);
    }

    @Override
    protected void onPause() {
        RnBridge.nativeLifecycle(window, Rn.LC_PAUSE, 0);
        super.onPause();
    }

    @Override
    protected void onStop() {
        RnBridge.nativeLifecycle(window, Rn.LC_STOP, 0);
        super.onStop();
    }

    @Override
    protected void onDestroy() {
        RnBridge.nativeLifecycle(window,
            isFinishing() && !isChangingConfigurations() ? Rn.LC_DESTROY_FINISHING : Rn.LC_DESTROY,
            0);
        super.onDestroy();
    }

    @Override
    protected void onSaveInstanceState(Bundle out) {
        super.onSaveInstanceState(out);
        RnBridge.nativeLifecycle(window, Rn.LC_SAVE, 0);
        out.putBoolean("dev.rustnative.saved", true);
    }

    @Override
    public void onConfigurationChanged(Configuration configuration) {
        super.onConfigurationChanged(configuration);
        RnBridge.nativeLifecycle(window, Rn.LC_CONFIGURATION, 0);
    }

    @Override
    public void onMultiWindowModeChanged(boolean multiWindow, Configuration configuration) {
        super.onMultiWindowModeChanged(multiWindow, configuration);
        RnBridge.nativeLifecycle(window, Rn.LC_MULTI_WINDOW, multiWindow ? 1 : 0);
    }

    @Override
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        RnBridge.nativeLifecycle(window, Rn.LC_TRIM, level);
    }

    @Override
    public void onLowMemory() {
        super.onLowMemory();
        RnBridge.nativeLifecycle(window, Rn.LC_LOW_MEMORY, 0);
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        RnBridge.nativeLifecycle(window, Rn.LC_FOCUS, focused ? 1 : 0);
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        RnBridge.nativeIntent(window, intent);
    }

    @Override
    public boolean dispatchGenericMotionEvent(android.view.MotionEvent event) {
        if (event.isFromSource(android.view.InputDevice.SOURCE_JOYSTICK)
            && event.getActionMasked() == android.view.MotionEvent.ACTION_MOVE) {
            float[] axes = {
                event.getAxisValue(android.view.MotionEvent.AXIS_X),
                event.getAxisValue(android.view.MotionEvent.AXIS_Y),
                event.getAxisValue(android.view.MotionEvent.AXIS_Z),
                event.getAxisValue(android.view.MotionEvent.AXIS_RZ),
                Math.max(event.getAxisValue(android.view.MotionEvent.AXIS_LTRIGGER),
                    event.getAxisValue(android.view.MotionEvent.AXIS_BRAKE)),
                Math.max(event.getAxisValue(android.view.MotionEvent.AXIS_RTRIGGER),
                    event.getAxisValue(android.view.MotionEvent.AXIS_GAS)),
                event.getAxisValue(android.view.MotionEvent.AXIS_HAT_X),
                event.getAxisValue(android.view.MotionEvent.AXIS_HAT_Y),
            };
            if (RnBridge.nativeGamepad(window, event.getDeviceId(), 0, 0, axes)) {
                return true;
            }
        }
        return super.dispatchGenericMotionEvent(event);
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        if ((event.getSource() & android.view.InputDevice.SOURCE_GAMEPAD)
                == android.view.InputDevice.SOURCE_GAMEPAD
            && KeyEvent.isGamepadButton(event.getKeyCode())
            && RnBridge.nativeGamepad(window, event.getDeviceId(), event.getKeyCode(),
                event.getAction(), null)) {
            return true;
        }
        // The back key is the system's back (below), not a key event.
        if (event.getKeyCode() != KeyEvent.KEYCODE_BACK
            && RnBridge.nativeKey(window, event.getAction(), event.getKeyCode(),
                event.getMetaState(), event.getUnicodeChar(), event.getRepeatCount(),
                event.getSource(),
                event.isSystem() || KeyEvent.isModifierKey(event.getKeyCode()))) {
            return true;
        }
        return super.dispatchKeyEvent(event);
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        RnBridge.nativeActivityResult(request, result, data);
    }

    @Override
    public void onRequestPermissionsResult(int request, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(request, permissions, results);
        RnServices.permissionsAnswered(request, permissions, results);
    }

    /** The first Tab lands where the tree begins, wherever that is on screen. */
    @Override
    public boolean onKeyDown(int code, KeyEvent event) {
        boolean back = event.hasModifiers(KeyEvent.META_SHIFT_ON);
        if (code == KeyEvent.KEYCODE_TAB && (back || event.hasNoModifiers())
            && getCurrentFocus() == null) {
            int direction = back ? android.view.View.FOCUS_BACKWARD : android.view.View.FOCUS_FORWARD;
            android.view.View first = root.focusSearch(null, direction);
            if (first != null && first.requestFocus(direction)) {
                return true;
            }
        }
        return super.onKeyDown(code, event);
    }

    // ---- Back. ----

    /**
     * Whether the application handles back right now. While it does, the
     * system's back gesture is the application's (with its predictive
     * progress); while it does not, the system's own back happens, unless
     * that would finish the activity.
     */
    void setBackHandled(boolean handled) {
        backHandled = handled;
        syncBack();
    }

    private void syncBack() {
        boolean wanted = backHandled || closesOnBack;
        if (Build.VERSION.SDK_INT < 33 || wanted == (backCallback != null)) {
            return;
        }
        OnBackInvokedDispatcher dispatcher = getOnBackInvokedDispatcher();
        if (wanted) {
            Object callback = Build.VERSION.SDK_INT >= 34 ? animated() : simple();
            dispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                (OnBackInvokedCallback) callback);
            backCallback = callback;
        } else {
            dispatcher.unregisterOnBackInvokedCallback((OnBackInvokedCallback) backCallback);
            backCallback = null;
        }
    }

    /**
     * Hands a phase of back to Rust. With no application behind this
     * activity nobody would answer, so back does what it does elsewhere:
     * it leaves.
     */
    private void back(int phase, float progress, int edge) {
        if (phase == Rn.BACK_INVOKED) {
            RnInput.giveUp(getCurrentFocus());
        }
        if (!RnBridge.nativeBack(window, phase, progress, edge) && phase == Rn.BACK_INVOKED) {
            finish();
        }
    }

    private Object simple() {
        return new OnBackInvokedCallback() {
            @Override
            public void onBackInvoked() {
                back(Rn.BACK_INVOKED, 1f, 0);
            }
        };
    }

    private Object animated() {
        return new OnBackAnimationCallback() {
            @Override
            public void onBackStarted(BackEvent event) {
                back(Rn.BACK_STARTED, event.getProgress(),
                    event.getSwipeEdge() == BackEvent.EDGE_RIGHT ? 2 : 1);
            }

            @Override
            public void onBackProgressed(BackEvent event) {
                back(Rn.BACK_PROGRESSED, event.getProgress(), 0);
            }

            @Override
            public void onBackCancelled() {
                back(Rn.BACK_CANCELLED, 0f, 0);
            }

            @Override
            public void onBackInvoked() {
                back(Rn.BACK_INVOKED, 1f, 0);
            }
        };
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onBackPressed() {
        // Before API 33 there is no callback: the key arrives here.
        if ((backHandled || closesOnBack) && Build.VERSION.SDK_INT < 33) {
            back(Rn.BACK_INVOKED, 1f, 0);
            return;
        }
        super.onBackPressed();
    }

    // ---- The options menu (a window's menu bar). ----

    @Override
    public boolean onCreateOptionsMenu(Menu menu) {
        return RnMenus.populate(this, menu);
    }

    @Override
    public boolean onPrepareOptionsMenu(Menu menu) {
        return RnMenus.populate(this, menu);
    }

    @Override
    public boolean onOptionsItemSelected(MenuItem item) {
        if (RnMenus.choose(this, item)) {
            return true;
        }
        return super.onOptionsItemSelected(item);
    }
}
