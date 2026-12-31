package dev.rustnative.android;

import android.Manifest;
import android.app.Activity;
import android.app.Application;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.ConnectivityManager;
import android.net.NetworkCapabilities;
import android.net.Uri;
import android.os.BatteryManager;
import android.os.Build;
import android.os.Bundle;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyInfo;
import android.security.keystore.KeyPermanentlyInvalidatedException;
import android.security.keystore.KeyProperties;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.security.KeyStore;
import java.util.ArrayList;
import java.util.List;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.SecretKeyFactory;
import javax.crypto.spec.GCMParameterSpec;

/**
 * The Java half of the portable services (`services/*`). Rust calls these
 * on whatever thread the service runs on; the ones that need an activity
 * post to the main thread and answer later — an activity result or a
 * permission answer — through {@link RnBridge}.
 *
 * <p>Errors come back as a message (a {@code String} result that is not
 * null), never as an exception crossing into Rust.
 */
final class RnServices {
    private RnServices() {}

    /** Request codes this class starts activities with: the base plus a token. */
    static final int REQUEST_BASE = 0x5200;
    /** In the code of a request to open a document: past every token (`answers.rs`). */
    private static final int OPENS = 0x1000;

    /**
     * Which run of the application this process is, counted on the disk:
     * the requests of one are told from those of the last by it.
     */
    static synchronized int nextRun() {
        SharedPreferences store =
            context.getSharedPreferences("rustnative.answers", Context.MODE_PRIVATE);
        int run = (store.getInt("run", 0) + 1) & Integer.MAX_VALUE;
        store.edit().putInt("run", run).commit();
        return run;
    }

    /** What kind of document {@code uri} is. */
    static String documentType(String uri) {
        return RnDocuments.typeOf(context, Uri.parse(uri), null);
    }

    private static Context context;
    /** The activity in front, for what needs one (file dialogs, permissions). */
    private static Activity top;
    /**
     * The activities the person can use, the last one resumed last: only
     * from one of them may another be started. Side by side there are
     * several, from Android 10 (main thread).
     */
    private static final ArrayList<Activity> RESUMED = new ArrayList<>();

    /** Records the application context and follows the activity in front. */
    static synchronized void init(Context application) {
        if (context != null) {
            return;
        }
        context = application.getApplicationContext();
        if (Build.VERSION.SDK_INT < 28) {
            // Before Android 9 the clipboard's manager makes its handler on
            // the thread that first asks for it, and a service may be called
            // from one that has no looper. The context keeps what it made.
            if (RnBridge.main().getLooper().isCurrentThread()) {
                context.getSystemService(ClipboardManager.class);
            } else {
                RnBridge.main().post(() -> context.getSystemService(ClipboardManager.class));
            }
        }
        ((Application) context).registerActivityLifecycleCallbacks(
            new Application.ActivityLifecycleCallbacks() {
                @Override public void onActivityCreated(Activity activity, Bundle saved) { top = activity; }
                @Override public void onActivityStarted(Activity activity) { top = activity; }
                @Override public void onActivityResumed(Activity activity) {
                    top = activity;
                    resumed(activity, true);
                    RnUpdateReceiver.show(activity);
                    // After this message: one made anew under a prompt is
                    // resumed and paused again within it.
                    final Question asked = open;
                    RnBridge.main().post(() -> back(activity, asked));
                }
                @Override public void onActivityPaused(Activity activity) {
                    resumed(activity, false);
                }
                @Override public void onActivityStopped(Activity activity) {}
                @Override public void onActivitySaveInstanceState(Activity activity, Bundle out) {}
                @Override public void onActivityDestroyed(Activity activity) {
                    if (top == activity) {
                        top = null;
                    }
                    if (open != null && open.activity == activity) {
                        if (activity.isFinishing()) {
                            // Nobody answered while it was there.
                            settle(false);
                        } else if (!(activity instanceof RnActivity)) {
                            open.moved = true;
                        }
                    }
                    if (activity.isFinishing()) {
                        // What waits for an activity may have none to wait for.
                        askNext();
                    }
                }
            });
    }

    /** The activity in front, if any. It may be stopped. */
    static Activity top() {
        return top;
    }

    /** {@code activity} is resumed, or no longer. */
    static void resumed(Activity activity, boolean on) {
        RESUMED.remove(activity);
        if (on) {
            RESUMED.add(activity);
        }
    }

    /** The resumed activity, the last one if there are several, or null (main thread). */
    static Activity resumed() {
        return RESUMED.isEmpty() ? null : RESUMED.get(RESUMED.size() - 1);
    }

    /** The resumed activity of {@code task}, or null (main thread). */
    static Activity resumed(int task) {
        for (Activity activity : RESUMED) {
            if (activity.getTaskId() == task) {
                return activity;
            }
        }
        return null;
    }

    static Context context() {
        return context;
    }

    static String packageName() {
        return context.getPackageName();
    }

    static String filesDir() {
        return context.getFilesDir().getAbsolutePath();
    }

    /** Private files that no backup and no transfer to another device takes along. */
    static String noBackupDir() {
        return context.getNoBackupFilesDir().getAbsolutePath();
    }

    static String cacheDir() {
        return context.getCacheDir().getAbsolutePath();
    }

    // ---- Clipboard. ----

    static String readClipboard() {
        ClipboardManager clipboard = context.getSystemService(ClipboardManager.class);
        if (clipboard == null || !clipboard.hasPrimaryClip()) {
            return null;
        }
        ClipData clip = clipboard.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) {
            return null;
        }
        CharSequence text = RnDocuments.textOf(context, clip.getItemAt(0));
        return text == null ? null : text.toString();
    }

    static void writeClipboard(String text) {
        ClipboardManager clipboard = context.getSystemService(ClipboardManager.class);
        if (clipboard != null) {
            clipboard.setPrimaryClip(ClipData.newPlainText("text", text));
        }
    }

    // ---- Intents: URLs and sharing. ----

    /** Opens {@code url} in whatever handles it; an error message, or null. */
    static String openUrl(String url) {
        Intent intent = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        try {
            context.startActivity(intent);
            return null;
        } catch (android.content.ActivityNotFoundException e) {
            return "nothing on this device opens " + url;
        }
    }

    /** Offers {@code text} to the share sheet; an error message, or null. */
    static String share(String text, String subject) {
        Intent send = new Intent(Intent.ACTION_SEND);
        send.setType("text/plain");
        send.putExtra(Intent.EXTRA_TEXT, text);
        if (subject != null) {
            send.putExtra(Intent.EXTRA_SUBJECT, subject);
        }
        Intent chooser = Intent.createChooser(send, null);
        chooser.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        try {
            context.startActivity(chooser);
            return null;
        } catch (android.content.ActivityNotFoundException e) {
            return "this device has no share sheet";
        }
    }

    // ---- Notifications. ----

    /** The channel notifications post on unless they name another. */
    static final String DEFAULT_CHANNEL = "rustnative.default";

    /**
     * Why no notification of ours would be shown, or null. Android says
     * nothing itself: it takes what is posted and drops it.
     */
    private static String unseen(NotificationManager manager) {
        if (Build.VERSION.SDK_INT >= 33
            && context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                != PackageManager.PERMISSION_GRANTED) {
            return "POST_NOTIFICATIONS is not granted: ask for Permission::Notifications first";
        }
        return manager.areNotificationsEnabled() ? null
            : "notifications are turned off for this application";
    }

    /**
     * Posts a notification on {@code channel} (created on first use), with
     * {@code actions} as (id, label) pairs whose taps return to the
     * application as surface actions. An error message, or null.
     */
    static String notify(int id, String channel, String title, String body, String[] actions) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager == null) {
            return "no notification manager";
        }
        String unseen = unseen(manager);
        if (unseen != null) {
            return unseen;
        }
        String name = channel == null ? DEFAULT_CHANNEL : channel;
        if (manager.getNotificationChannel(name) == null) {
            manager.createNotificationChannel(new NotificationChannel(name,
                name.equals(DEFAULT_CHANNEL) ? "Notifications" : name,
                NotificationManager.IMPORTANCE_DEFAULT));
        }
        android.app.Notification.Builder builder = new android.app.Notification.Builder(context, name)
            .setSmallIcon(icon())
            .setContentTitle(title)
            .setContentText(body)
            .setAutoCancel(true)
            .setContentIntent(RnSurfaceActivity.pending(context, "notification", ""));
        for (int i = 0; actions != null && i + 1 < actions.length; i += 2) {
            builder.addAction(new android.app.Notification.Action.Builder(null, actions[i + 1],
                RnSurfaceActivity.pending(context, "notification", actions[i])).build());
        }
        manager.notify(id, builder.build());
        return null;
    }

    /** Notification ids stay below this; an ongoing activity's are above it (`surfaces.rs`). */
    private static final int NOTIFICATION_IDS = 0x4000_0000;

    /**
     * The next notification's id. The count outlives the process, as the
     * notifications do: a new run's first one must not replace the last
     * run's (L6-F72). It is on the disk before the id is used: a process
     * may end right after it posts.
     */
    static synchronized int nextNotification() {
        SharedPreferences store =
            context.getSharedPreferences("rustnative.notifications", Context.MODE_PRIVATE);
        int id = store.getInt("next", 1);
        store.edit().putInt("next", id + 1 < NOTIFICATION_IDS ? id + 1 : 1).commit();
        return id;
    }

    /** Ongoing: a notification that stays, with progress (−1: indeterminate). */
    static String ongoing(int id, String title, String body, int progress, String[] actions) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager == null) {
            return "no notification manager";
        }
        String unseen = unseen(manager);
        if (unseen != null) {
            return unseen;
        }
        if (manager.getNotificationChannel(DEFAULT_CHANNEL) == null) {
            manager.createNotificationChannel(new NotificationChannel(DEFAULT_CHANNEL,
                "Notifications", NotificationManager.IMPORTANCE_DEFAULT));
        }
        android.app.Notification.Builder builder = new android.app.Notification.Builder(context, DEFAULT_CHANNEL)
            .setSmallIcon(icon())
            .setContentTitle(title)
            .setContentText(body)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setProgress(100, Math.max(0, progress), progress < 0)
            .setContentIntent(RnSurfaceActivity.pending(context, "ongoing", ""));
        for (int i = 0; actions != null && i + 1 < actions.length; i += 2) {
            builder.addAction(new android.app.Notification.Action.Builder(null, actions[i + 1],
                RnSurfaceActivity.pending(context, "ongoing", actions[i])).build());
        }
        manager.notify(id, builder.build());
        return null;
    }

    static boolean channelExists(String name) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        return manager != null && manager.getNotificationChannel(name) != null;
    }

    /**
     * Publishes the launcher's shortcuts (a long press on the icon): each
     * opens the application with its arguments as a surface action.
     */
    static String setShortcuts(String[] labels, String[] arguments) {
        android.content.pm.ShortcutManager manager = context.getSystemService(android.content.pm.ShortcutManager.class);
        if (manager == null) {
            return "this launcher has no shortcuts";
        }
        List<android.content.pm.ShortcutInfo> shortcuts = new ArrayList<>();
        int count = Math.min(labels.length, manager.getMaxShortcutCountPerActivity());
        for (int i = 0; i < count; i++) {
            shortcuts.add(new android.content.pm.ShortcutInfo.Builder(context, "rustnative." + i)
                .setShortLabel(labels[i])
                .setRank(i)
                .setIntent(RnSurfaceActivity.intent(context, "shortcut", arguments[i]))
                .build());
        }
        try {
            manager.setDynamicShortcuts(shortcuts);
            return null;
        } catch (IllegalStateException e) {
            return "the launcher refused the shortcuts: " + e;
        }
    }

    /** The published shortcuts' labels (tests read them). */
    static String[] shortcuts() {
        android.content.pm.ShortcutManager manager = context.getSystemService(android.content.pm.ShortcutManager.class);
        List<String> labels = new ArrayList<>();
        if (manager != null) {
            List<android.content.pm.ShortcutInfo> published = new ArrayList<>(manager.getDynamicShortcuts());
            published.sort((a, b) -> Integer.compare(a.getRank(), b.getRank()));
            for (android.content.pm.ShortcutInfo shortcut : published) {
                labels.add(String.valueOf(shortcut.getShortLabel()));
            }
        }
        return labels.toArray(new String[0]);
    }

    // ---- Updates (sideloaded installations only; `update.rs`). ----

    /**
     * The package that installed this application (null: Android names none).
     * Throws when that cannot be found out, which is not the same.
     */
    static String installer() throws Exception {
        if (Build.VERSION.SDK_INT >= 30) {
            return context.getPackageManager()
                .getInstallSourceInfo(context.getPackageName()).getInstallingPackageName();
        }
        return context.getPackageManager().getInstallerPackageName(context.getPackageName());
    }

    /**
     * Installs an APK through the system package installer, which asks the
     * person to confirm, and waits for the outcome, at most
     * {@link RnUpdateReceiver#WAIT_MILLIS}: an error message, or null once
     * it is installed (an application that replaced itself has usually
     * ended by then). Never on the main thread, which has to show
     * the confirmation ({@link RnUpdateReceiver}).
     */
    static String installPackage(byte[] apk) {
        if (android.os.Looper.myLooper() == android.os.Looper.getMainLooper()) {
            return "an update is installed off the main thread: it waits for the person";
        }
        android.content.pm.PackageInstaller installer = context.getPackageManager().getPackageInstaller();
        int id = -1;
        try {
            RnUpdateReceiver.Outcome outcome = RnUpdateReceiver.open(context, installer);
            id = outcome.session;
            try (android.content.pm.PackageInstaller.Session session = installer.openSession(id)) {
                try (OutputStream out = session.openWrite("update.apk", 0, apk.length)) {
                    out.write(apk);
                    session.fsync(out);
                }
                session.commit(RnUpdateReceiver.status(context, id).getIntentSender());
            }
            return outcome.await(installer, RnUpdateReceiver.WAIT_MILLIS);
        } catch (Exception e) {
            RnUpdateReceiver.abandon(installer, id);
            return e.toString();
        } finally {
            RnUpdateReceiver.forget(id);
        }
    }

    // ---- Widgets and tiles (their components keep what Rust sends). ----

    static boolean updateWidget(String id, String title, String[] lines, String[] actions) {
        return RnWidgetProvider.update(context, id, title, lines, actions);
    }

    static String widgetContent(String id) {
        return RnWidgetProvider.content(context, id);
    }

    static boolean updateTile(String id, String label, String subtitle, boolean active) {
        return RnTileService.update(context, id, label, subtitle, active);
    }

    static String[] tileState(String id) {
        return RnTileService.state(context, id);
    }

    static void cancelNotification(int id) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager != null) {
            manager.cancel(id);
        }
    }

    /** Whether notification {@code id} is showing (tests read it back). */
    static boolean notificationShowing(int id) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager == null) {
            return false;
        }
        for (android.service.notification.StatusBarNotification shown : manager.getActiveNotifications()) {
            if (shown.getId() == id) {
                return true;
            }
        }
        return false;
    }

    private static int icon() {
        int icon = context.getApplicationInfo().icon;
        return icon != 0 ? icon : android.R.drawable.ic_dialog_info;
    }

    // ---- File dialogs: the Storage Access Framework. ----

    /**
     * Starts the system picker: kind 0 opens a file, 1 creates one, 2 picks
     * a folder. The answer arrives as the activity result for
     * {@code REQUEST_BASE + token}, and {@code OPENS} for a file to open.
     * An error message, or null.
     */
    static String pickDocument(final int token, final int kind, final String[] extensions, final String title) {
        List<String> types = new ArrayList<>();
        for (String extension : extensions) {
            String type = android.webkit.MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension);
            if (type != null && !types.contains(type)) {
                types.add(type);
            }
        }
        final String[] mimeTypes = types.toArray(new String[0]);
        final Activity activity = top;
        if (activity == null) {
            return "no activity is in front to show the picker over";
        }
        final Intent intent;
        if (kind == 2) {
            intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        } else {
            intent = new Intent(kind == 1 ? Intent.ACTION_CREATE_DOCUMENT : Intent.ACTION_OPEN_DOCUMENT);
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            intent.setType(mimeTypes.length == 1 ? mimeTypes[0] : kind == 1 ? "application/octet-stream" : "*/*");
            if (mimeTypes.length > 1) {
                intent.putExtra(Intent.EXTRA_MIME_TYPES, mimeTypes);
            }
            if (kind == 1 && title != null) {
                intent.putExtra(Intent.EXTRA_TITLE, title);
            }
        }
        final int request = REQUEST_BASE + token + (kind == 0 ? OPENS : 0);
        RnBridge.main().post(new Runnable() {
            @Override
            public void run() {
                try {
                    activity.startActivityForResult(intent, request);
                } catch (android.content.ActivityNotFoundException e) {
                    RnBridge.nativeActivityResult(request, Activity.RESULT_CANCELED, null);
                }
            }
        });
        return null;
    }

    /** The document an activity result chose (its content URI), or null. */
    static String resultUri(Intent data) {
        Uri uri = data == null ? null : RnDocuments.foreign(context, data.getData());
        if (uri == null) {
            return null;
        }
        int flags = Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION;
        try {
            context.getContentResolver().takePersistableUriPermission(uri, flags & data.getFlags());
        } catch (SecurityException ignored) {
            // Not persistable: the grant lasts while the application runs.
        }
        return uri.toString();
    }

    /** Another application's document's bytes, or null. */
    static byte[] readUri(String uri) {
        return RnDocuments.read(context, uri);
    }

    /** Copies another application's document into {@code file} ({@link RnDocuments#copyOut}). */
    static String documentOut(String uri, String file) {
        try {
            return RnDocuments.copyOut(context, RnDocuments.named(context, uri), file);
        } catch (java.io.IOException refused) {
            return RnDocuments.CLOSED + refused.getMessage();
        }
    }

    /** Replaces another application's document with {@code file}; an error message, or null. */
    static String documentIn(String uri, String file) {
        try {
            return RnDocuments.copyIn(context, RnDocuments.named(context, uri), file);
        } catch (java.io.IOException refused) {
            return refused.getMessage();
        }
    }

    // ---- Permissions. ----

    // The portable states (`PermissionState`), as numbers.
    static final int NOT_ASKED = 0;
    static final int GRANTED = 1;
    static final int LIMITED = 2;
    static final int DENIED = 3;
    static final int PERMANENTLY_DENIED = 4;

    /** The Android permissions behind a portable one (`Permission` as a number). */
    static String[] permissionsFor(int permission) {
        switch (permission) {
            case 0: return new String[] {Manifest.permission.CAMERA};
            case 1: return new String[] {Manifest.permission.RECORD_AUDIO};
            case 2: return new String[] {Manifest.permission.ACCESS_FINE_LOCATION,
                Manifest.permission.ACCESS_COARSE_LOCATION};
            case 3: return Build.VERSION.SDK_INT >= 33
                ? new String[] {Manifest.permission.POST_NOTIFICATIONS} : new String[0];
            case 4: return new String[] {Manifest.permission.READ_CONTACTS};
            case 5:
                if (Build.VERSION.SDK_INT >= 34) {
                    return new String[] {Manifest.permission.READ_MEDIA_IMAGES,
                        Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED};
                }
                return new String[] {Build.VERSION.SDK_INT >= 33
                    ? Manifest.permission.READ_MEDIA_IMAGES : Manifest.permission.READ_EXTERNAL_STORAGE};
            case 6: return Build.VERSION.SDK_INT >= 31
                ? new String[] {Manifest.permission.BLUETOOTH_CONNECT} : new String[0];
            default: return new String[0];
        }
    }

    private static SharedPreferences asked() {
        return context.getSharedPreferences("rustnative.permissions", Context.MODE_PRIVATE);
    }

    private static boolean granted(String permission) {
        return context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }

    /** Where a portable permission stands. */
    static int permissionState(int permission) {
        String[] names = permissionsFor(permission);
        if (names.length == 0) {
            // An install-time permission on this API level.
            if (permission == 3) {
                NotificationManager manager = context.getSystemService(NotificationManager.class);
                return manager != null && manager.areNotificationsEnabled() ? GRANTED : PERMANENTLY_DENIED;
            }
            return GRANTED;
        }
        if (granted(names[0])) {
            return GRANTED;
        }
        // Part of it: approximate location, or the photos the person chose.
        if (names.length > 1 && granted(names[1])) {
            return LIMITED;
        }
        // Android says so only of what the person refused, once.
        Activity activity = top;
        if (activity != null && activity.shouldShowRequestPermissionRationale(names[0])) {
            return DENIED;
        }
        if (!asked().getBoolean(names[0], false)) {
            return NOT_ASKED;
        }
        // Asked, refused, and Android will not show the prompt again
        // ("don't ask again", twice refused, or policy).
        return PERMANENTLY_DENIED;
    }

    /** One request for a portable permission, until it is told that it is over. */
    private static final class Question {
        final int token;
        final int permission;
        final String[] names;
        /** The activity that asks, once Android was asked. */
        Activity activity;
        /** Whether the person had refused before, and may be asked again. */
        boolean explained;
        /**
         * Whether that activity went and another is to come in its place, as
         * when the device is turned: Android answers that one.
         */
        boolean moved;
        long since;

        Question(int token, int permission) {
            this.token = token;
            this.permission = permission;
            this.names = permissionsFor(permission);
        }
    }

    /**
     * The requests that wait for the one before them: an activity can ask
     * Android one at a time, and hears at once, with no results, of any
     * other. And those made while the person does not use the application:
     * they are asked once an activity is resumed, so that the next time it
     * is, the prompt has been there and is gone (main thread, with
     * {@link #open}).
     */
    private static final java.util.ArrayDeque<Question> QUESTIONS = new java.util.ArrayDeque<>();
    /** The request Android has now. */
    private static Question open;
    /** No person has read a prompt and closed it within this time. */
    private static final long PROMPT_MILLIS = 400;

    /**
     * Asks for a portable permission; that it is over arrives as the
     * permissions result for {@code REQUEST_BASE + token}. False when there
     * is nothing to ask (no activity, or an install-time permission).
     */
    static boolean requestPermission(int token, int permission) {
        final Question question = new Question(token, permission);
        if (question.names.length == 0 || top == null) {
            return false;
        }
        RnBridge.main().post(() -> {
            QUESTIONS.add(question);
            askNext();
        });
        return true;
    }

    private static void askNext() {
        while (open == null && !QUESTIONS.isEmpty()) {
            Question next = QUESTIONS.element();
            int state = permissionState(next.permission);
            // The one before it may have answered this one too.
            if (top == null || state == GRANTED || state == PERMANENTLY_DENIED) {
                QUESTIONS.remove();
                over(next);
                continue;
            }
            if (!RESUMED.contains(top)) {
                return;
            }
            QUESTIONS.remove();
            next.activity = top;
            next.explained = next.activity.shouldShowRequestPermissionRationale(next.names[0]);
            next.since = android.os.SystemClock.uptimeMillis();
            open = next;
            next.activity.requestPermissions(next.names, REQUEST_BASE + next.token);
        }
    }

    private static void over(Question question) {
        RnBridge.nativePermissions(REQUEST_BASE + question.token, new String[0], new int[0]);
    }

    /**
     * What Android answered to {@code request} (main thread). With no
     * results the person was not asked, or was interrupted.
     */
    static void permissionsAnswered(int request, String[] permissions, int[] results) {
        if (open != null && request == REQUEST_BASE + open.token) {
            settle(results.length > 0);
        } else {
            RnBridge.nativePermissions(request, permissions, results);
        }
    }

    /**
     * {@code activity} was resumed while Android had {@code asked}, or no
     * request. Android answers before that: the request is over, though its
     * activity, one of the application's own around a {@link RustNativeView},
     * told nobody.
     */
    private static void back(Activity activity, Question asked) {
        if (!RESUMED.contains(activity)) {
            return;
        }
        if (asked != null && open == asked && (asked.moved || asked.activity == activity)) {
            settle(true);
        }
        askNext();
    }

    private static void settle(boolean answered) {
        Question was = open;
        open = null;
        if (answered && decided(was)) {
            SharedPreferences.Editor editor = asked().edit();
            for (String name : was.names) {
                editor.putBoolean(name, true);
            }
            editor.apply();
        }
        over(was);
        askNext();
    }

    /**
     * Whether the person allowed or refused what {@code question} asks, or
     * nobody can. Android calls a prompt that was closed without a choice
     * refused, as one it did not show. Only a refusal turns the rationale on,
     * or off when it is the second.
     */
    private static boolean decided(Question question) {
        String name = question.names[0];
        return granted(name) || question.explained
            || question.activity.shouldShowRequestPermissionRationale(name)
            || (question.names.length > 1 && granted(question.names[1]))
            || android.os.SystemClock.uptimeMillis() - question.since < PROMPT_MILLIS
            || !declared(name);
    }

    private static boolean declared(String permission) {
        try {
            String[] declared = context.getPackageManager()
                .getPackageInfo(context.getPackageName(), PackageManager.GET_PERMISSIONS)
                .requestedPermissions;
            return declared != null && java.util.Arrays.asList(declared).contains(permission);
        } catch (PackageManager.NameNotFoundException impossible) {
            return false;
        }
    }

    /** Opens this application's settings page. */
    static boolean openSettings() {
        Intent intent = new Intent(android.provider.Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
            Uri.fromParts("package", context.getPackageName(), null));
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        try {
            context.startActivity(intent);
            return true;
        } catch (android.content.ActivityNotFoundException e) {
            return false;
        }
    }

    // ---- Secure storage: an AES-GCM key in the Android Keystore. ----

    private static final String KEY_ALIAS = "rustnative.secure-storage";

    /** Android's version, for the look-up below; the suite tries an older one's. */
    static int keystoreSdk = Build.VERSION.SDK_INT;

    /**
     * The key, or null when it is certain that there is none. Throws when
     * that cannot be found out.
     */
    private static synchronized SecretKey storedKey() throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        // Not `containsAlias`: that says no as well when the Keystore fails.
        SecretKey key = (SecretKey) store.getKey(KEY_ALIAS, null);
        if (key != null || keystoreSdk >= 31) {
            return key;
        }
        // And so does this before Android 12. A Keystore that finds a key just
        // made, before and after it finds none here, does not fail.
        try {
            probe(store, true);
            key = (SecretKey) store.getKey(KEY_ALIAS, null);
            if (key == null) {
                probe(store, false);
            }
            return key;
        } finally {
            try {
                store.deleteEntry(PROBE_ALIAS);
            } catch (java.security.KeyStoreException e) {
                // The next look makes it anew.
            }
        }
    }

    private static final String PROBE_ALIAS = KEY_ALIAS + ".probe";

    /** Throws unless {@code store} finds a key that is there, {@code made} now or before. */
    private static void probe(KeyStore store, boolean made) {
        try {
            if (made) {
                KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
                generator.init(new KeyGenParameterSpec.Builder(PROBE_ALIAS, KeyProperties.PURPOSE_ENCRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build());
                generator.generateKey();
            }
            if (store.getKey(PROBE_ALIAS, null) != null) {
                return;
            }
        } catch (Exception e) {
            throw new IllegalStateException("the Keystore does not say whether it has the key", e);
        }
        throw new IllegalStateException("the Keystore does not find a key that is there");
    }

    /**
     * The key, made when the Keystore says that there is none, or that the
     * one there will never open anything again. At any other failure it stays:
     * a new key takes its place, and all it sealed is lost. One caller at a
     * time, or the second would replace the key the first has just made.
     */
    private static synchronized SecretKey key() throws Exception {
        try {
            SecretKey stored = storedKey();
            if (stored != null) {
                return stored;
            }
        } catch (java.security.UnrecoverableKeyException e) {
            if (!goneForGood(e)) {
                throw e;
            }
        }
        return newKey();
    }

    /** A cipher that seals. */
    private static synchronized Cipher sealing() throws Exception {
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        try {
            cipher.init(Cipher.ENCRYPT_MODE, key());
        } catch (KeyPermanentlyInvalidatedException e) {
            cipher.init(Cipher.ENCRYPT_MODE, newKey());
        }
        return cipher;
    }

    /**
     * Whether {@code e} says that the key will never open anything again: it
     * was invalidated (the look-up says so without a cause, a use of it with
     * the exception of that name), it is damaged, or it is no longer there.
     */
    private static boolean goneForGood(Throwable e) {
        for (; e != null; e = e.getCause()) {
            if (e instanceof KeyPermanentlyInvalidatedException
                || (e instanceof java.security.UnrecoverableKeyException && e.getCause() == null)) {
                return true;
            }
            if (Build.VERSION.SDK_INT >= 33 && e instanceof android.security.KeyStoreException) {
                int code = ((android.security.KeyStoreException) e).getNumericErrorCode();
                return code == android.security.KeyStoreException.ERROR_KEY_CORRUPTED
                    || code == android.security.KeyStoreException.ERROR_KEY_DOES_NOT_EXIST;
            }
        }
        return false;
    }

    private static SecretKey newKey() throws Exception {
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        KeyGenParameterSpec.Builder spec = new KeyGenParameterSpec.Builder(KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256);
        if (Build.VERSION.SDK_INT >= 28
            && context.getPackageManager().hasSystemFeature(PackageManager.FEATURE_STRONGBOX_KEYSTORE)) {
            try {
                generator.init(spec.setIsStrongBoxBacked(true).build());
                return generator.generateKey();
            } catch (Exception strongBoxRefused) {
                spec.setIsStrongBoxBacked(false);
            }
        }
        generator.init(spec.build());
        return generator.generateKey();
    }

    /** Whether the key lives in secure hardware (a TEE or StrongBox). */
    static boolean secureHardware() {
        try {
            SecretKey key = key();
            KeyInfo info = (KeyInfo) SecretKeyFactory.getInstance(key.getAlgorithm(), "AndroidKeyStore")
                .getKeySpec(key, KeyInfo.class);
            if (Build.VERSION.SDK_INT >= 31) {
                int level = info.getSecurityLevel();
                return level == KeyProperties.SECURITY_LEVEL_TRUSTED_ENVIRONMENT
                    || level == KeyProperties.SECURITY_LEVEL_STRONGBOX;
            }
            return info.isInsideSecureHardware();
        } catch (Exception e) {
            return false;
        }
    }

    private static File secret(String name) {
        File directory = new File(context.getFilesDir(), "rustnative/secrets");
        directory.mkdirs();
        StringBuilder hex = new StringBuilder();
        for (byte b : name.getBytes(java.nio.charset.StandardCharsets.UTF_8)) {
            hex.append(String.format("%02x", b));
        }
        return new File(directory, hex.toString());
    }

    /** Whether {@code e} says that the Keystore is not there or did not answer. */
    static boolean unavailable(Throwable e) {
        for (; e != null; e = e.getCause()) {
            // It has no Keystore service to call, or lost the one it had. The
            // class of the second is hidden.
            if (e instanceof IllegalStateException
                || e.getClass().getName().equals("android.security.keystore.KeyStoreConnectException")) {
                return true;
            }
            if (Build.VERSION.SDK_INT >= 33 && e instanceof android.security.KeyStoreException) {
                android.security.KeyStoreException refusal = (android.security.KeyStoreException) e;
                int code = refusal.getNumericErrorCode();
                return refusal.isSystemError() && (refusal.isTransientFailure()
                    || code == android.security.KeyStoreException.ERROR_INTERNAL_SYSTEM_ERROR
                    || code == android.security.KeyStoreException.ERROR_KEYSTORE_UNINITIALIZED);
            }
        }
        return false;
    }

    /** An answer of {@link #openSecret}: what {@code told} is, and it. */
    private static byte[] answer(int kind, byte[] told) {
        byte[] answer = new byte[1 + told.length];
        answer[0] = (byte) kind;
        System.arraycopy(told, 0, answer, 1, told.length);
        return answer;
    }

    private static byte[] refusal(Exception e) {
        return answer(unavailable(e) ? Rn.SECRET_UNAVAILABLE : Rn.SECRET_REFUSED,
            e.toString().getBytes(java.nio.charset.StandardCharsets.UTF_8));
    }

    /** Seals {@code value} under {@code name}; null, or why not ({@link Rn#SECRET_REFUSED}). */
    static byte[] sealSecret(String name, byte[] value) {
        try {
            Cipher cipher = sealing();
            byte[] iv = cipher.getIV();
            byte[] sealed = cipher.doFinal(value);
            keep(secret(name), iv, sealed);
            return null;
        } catch (Exception e) {
            return refusal(e);
        }
    }

    /** Replaces {@code file}; one caller at a time, for two of one name write one other file first. */
    private static synchronized void keep(File file, byte[] iv, byte[] sealed) throws java.io.IOException {
        File temporary = new File(file.getPath() + ".tmp");
        try (FileOutputStream out = new FileOutputStream(temporary)) {
            out.write(iv.length);
            out.write(iv);
            out.write(sealed);
            out.getFD().sync();
        }
        if (!temporary.renameTo(file)) {
            throw new java.io.IOException("could not replace " + file);
        }
    }

    /**
     * The secret under {@code name} after {@link Rn#SECRET_OPENED}, why not
     * after another number, or null when there is none.
     */
    static byte[] openSecret(String name) {
        File file = secret(name);
        if (!file.exists()) {
            return null;
        }
        try {
            byte[] stored;
            try (InputStream in = new java.io.FileInputStream(file)) {
                stored = drain(in);
            }
            SecretKey key = storedKey();
            if (key == null) {
                throw new java.security.UnrecoverableKeyException("the key that sealed it is gone");
            }
            int length = stored[0];
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(128, stored, 1, length));
            return answer(Rn.SECRET_OPENED,
                cipher.doFinal(stored, 1 + length, stored.length - 1 - length));
        } catch (Exception e) {
            return refusal(e);
        }
    }

    static boolean deleteSecret(String name) {
        File file = secret(name);
        return !file.exists() || file.delete();
    }

    // ---- Locale: ICU. ----

    private static android.icu.util.ULocale locale(String tag) {
        return android.icu.util.ULocale.forLanguageTag(tag);
    }

    static String formatNumber(String tag, double value, int decimals) {
        android.icu.text.NumberFormat format = android.icu.text.NumberFormat.getInstance(locale(tag));
        format.setMinimumFractionDigits(decimals);
        format.setMaximumFractionDigits(decimals);
        return format.format(value);
    }

    static String formatCurrency(String tag, double value, String currency) {
        android.icu.text.NumberFormat format = android.icu.text.NumberFormat.getCurrencyInstance(locale(tag));
        format.setCurrency(android.icu.util.Currency.getInstance(currency));
        return format.format(value);
    }

    static String formatDate(String tag, int year, int month, int day, boolean long_) {
        android.icu.util.Calendar calendar = android.icu.util.Calendar.getInstance(
            android.icu.util.TimeZone.GMT_ZONE, locale(tag));
        calendar.clear();
        calendar.set(year, month - 1, day);
        return android.icu.text.DateFormat.getDateInstance(
            long_ ? android.icu.text.DateFormat.LONG : android.icu.text.DateFormat.SHORT, locale(tag))
            .format(calendar.getTime());
    }

    static String formatTime(String tag, int hour, int minute, int second) {
        android.icu.util.Calendar calendar = android.icu.util.Calendar.getInstance(
            android.icu.util.TimeZone.GMT_ZONE, locale(tag));
        calendar.clear();
        calendar.set(1970, 0, 1, hour, minute, second);
        android.icu.text.DateFormat format = android.icu.text.DateFormat.getTimeInstance(
            android.icu.text.DateFormat.SHORT, locale(tag));
        format.setTimeZone(android.icu.util.TimeZone.GMT_ZONE);
        return format.format(calendar.getTime());
    }

    static int compare(String tag, String a, String b) {
        return Integer.signum(android.icu.text.Collator.getInstance(locale(tag)).compare(a, b));
    }

    static String upper(String tag, String text) {
        return android.icu.lang.UCharacter.toUpperCase(locale(tag), text);
    }

    static String lower(String tag, String text) {
        return android.icu.lang.UCharacter.toLowerCase(locale(tag), text);
    }

    // ---- Conditions. ----

    static boolean network() {
        ConnectivityManager manager = context.getSystemService(ConnectivityManager.class);
        if (manager == null) {
            throw new IllegalStateException("no connectivity service");
        }
        NetworkCapabilities capabilities = manager.getNetworkCapabilities(manager.getActiveNetwork());
        return capabilities != null
            && capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET);
    }

    static boolean charging() {
        BatteryManager battery = context.getSystemService(BatteryManager.class);
        if (battery == null) {
            throw new IllegalStateException("no battery service");
        }
        return battery.isCharging();
    }

    // ---- Images. ----

    /**
     * The width and height of the picture that {@code bytes} declare, as it is
     * shown ({@link #orientation}), read without decoding (-1 when unreadable).
     */
    static int[] bounds(byte[] bytes) {
        BitmapFactory.Options bounds = new BitmapFactory.Options();
        bounds.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(bytes, 0, bytes.length, bounds);
        return orientation(bytes, bounds.outMimeType) < 5
            ? new int[] {bounds.outWidth, bounds.outHeight}
            : new int[] {bounds.outHeight, bounds.outWidth};
    }

    /**
     * How the camera was held (Exif's 1 to 8; from 5 on the picture lies on
     * its side), which {@code BitmapFactory} does not look at; 1 where the
     * picture does not say. Before Android 11 a PNG or a WebP never says:
     * its {@code ExifInterface} reads neither. {@code BitmapFactory} does turn
     * the kinds left out here itself (HEIF, AVIF), whose containers say it in
     * their own way.
     */
    private static int orientation(byte[] bytes, String type) {
        if (!"image/jpeg".equals(type) && !"image/png".equals(type) && !"image/webp".equals(type)) {
            return 1;
        }
        int said;
        try {
            said = new android.media.ExifInterface(exif(bytes))
                .getAttributeInt(android.media.ExifInterface.TAG_ORIENTATION, 1);
        } catch (java.io.IOException | RuntimeException unreadable) {
            // The picture itself may be whole.
            return 1;
        }
        return said >= 1 && said <= 8 ? said : 1;
    }

    /**
     * The picture {@code bytes} for {@code ExifInterface}. Android 8.0's asks
     * for 5000 bytes at once to see what kind of picture it is, and says
     * nothing of one that is shorter: zeros follow it here. No version reads
     * them after a whole picture, which says itself where it ends.
     */
    static java.io.InputStream exif(byte[] bytes) {
        return new java.io.ByteArrayInputStream(
            bytes.length < 5000 ? java.util.Arrays.copyOf(bytes, 5000) : bytes);
    }

    /**
     * Decodes {@code bytes} subsampled by {@code sample} (a power of two the
     * caller chose, so the bitmap stays within its pixel limit before it is
     * allocated), then scaled down to fit {@code width}×{@code height} as it
     * is shown: the width, the height, then ARGB pixels; null when the bytes
     * are not an image the platform decodes.
     */
    static int[] decode(byte[] bytes, int sample, int width, int height) {
        BitmapFactory.Options options = new BitmapFactory.Options();
        options.inPreferredConfig = Bitmap.Config.ARGB_8888;
        options.inSampleSize = Math.max(1, sample);
        Bitmap bitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.length, options);
        if (bitmap == null) {
            return null;
        }
        int orientation = orientation(bytes, options.outMimeType);
        boolean lies = orientation >= 5;
        if (lies) {
            int side = width;
            width = height;
            height = side;
        }
        if (width > 0 && height > 0 && (bitmap.getWidth() > width || bitmap.getHeight() > height)) {
            double scale = Math.min((double) width / bitmap.getWidth(), (double) height / bitmap.getHeight());
            bitmap = Bitmap.createScaledBitmap(bitmap,
                Math.max(1, (int) Math.round(bitmap.getWidth() * scale)),
                Math.max(1, (int) Math.round(bitmap.getHeight() * scale)), true);
        }
        int w = bitmap.getWidth();
        int h = bitmap.getHeight();
        int[] out = new int[2 + w * h];
        out[0] = lies ? h : w;
        out[1] = lies ? w : h;
        if (orientation == 1) {
            bitmap.getPixels(out, 2, w, 0, 0, w, h);
            return out;
        }
        // Row by row to where each pixel is shown: a turned bitmap would be a
        // second one of the same size.
        boolean fromRight = orientation == 2 || orientation == 3 || orientation == 7 || orientation == 8;
        boolean fromBelow = orientation == 3 || orientation == 4 || orientation == 6 || orientation == 7;
        int right = lies ? h : 1;
        int down = lies ? 1 : w;
        int start = 2 + (fromRight ? (w - 1) * right : 0) + (fromBelow ? (h - 1) * down : 0);
        right = fromRight ? -right : right;
        down = fromBelow ? -down : down;
        int[] row = new int[w];
        for (int y = 0; y < h; y++) {
            bitmap.getPixels(row, 0, w, 0, y, w, 1);
            for (int x = 0; x < w; x++) {
                out[start + y * down + x * right] = row[x];
            }
        }
        return out;
    }

    // ---- Printing: a PDF, to a file or through the system's print UI. ----

    /** A4 in points, as {@code PdfDocument} counts, and what stays white around the text. */
    private static final int PAPER_WIDTH = 595;
    private static final int PAPER_HEIGHT = 842;
    private static final int PAPER_MARGIN = 56;
    private static final int LINE_HEIGHT = 15;

    /**
     * Lays the pages' lines out as a PDF in {@code path}; an error message,
     * or null. A line wider than the paper goes on in the next one, and
     * lines past its end on another sheet.
     */
    static String writePdf(String path, String[] lines, int[] pageStarts) {
        android.graphics.pdf.PdfDocument document = new android.graphics.pdf.PdfDocument();
        android.graphics.Paint paint = new android.graphics.Paint();
        paint.setTextSize(11);
        int sheets = 0;
        try {
            for (int page = 0; page < pageStarts.length; page++) {
                int end = page + 1 < pageStarts.length ? pageStarts[page + 1] : lines.length;
                android.graphics.pdf.PdfDocument.Page sheet = sheet(document, ++sheets);
                int y = PAPER_MARGIN;
                for (int line = pageStarts[page]; line < end; line++) {
                    String text = lines[line];
                    int from = 0;
                    do {
                        if (y > PAPER_HEIGHT - PAPER_MARGIN) {
                            document.finishPage(sheet);
                            sheet = sheet(document, ++sheets);
                            y = PAPER_MARGIN;
                        }
                        int to = lineEnd(text, from, paint);
                        sheet.getCanvas().drawText(text, from, to, PAPER_MARGIN, y, paint);
                        y += LINE_HEIGHT;
                        from = to;
                    } while (from < text.length());
                }
                document.finishPage(sheet);
            }
            try (FileOutputStream out = new FileOutputStream(path)) {
                document.writeTo(out);
            }
            return null;
        } catch (Exception e) {
            return e.toString();
        } finally {
            document.close();
        }
    }

    private static android.graphics.pdf.PdfDocument.Page sheet(
        android.graphics.pdf.PdfDocument document, int number) {
        return document.startPage(new android.graphics.pdf.PdfDocument.PageInfo.Builder(
            PAPER_WIDTH, PAPER_HEIGHT, number).create());
    }

    /** Where the line of {@code text} that begins at {@code from} ends: after a space if it can. */
    private static int lineEnd(String text, int from, android.graphics.Paint paint) {
        int fits = from + paint.breakText(text, from, text.length(), true,
            PAPER_WIDTH - 2 * PAPER_MARGIN, null);
        if (fits >= text.length()) {
            return text.length();
        }
        int space = text.lastIndexOf(' ', fits);
        // One character at least, or it would never end.
        return space > from ? space + 1 : Math.max(fits, text.offsetByCodePoints(from, 1));
    }

    /**
     * Hands the PDF at {@code path} to the system's print UI, and removes it
     * once that is done with it; an error message, or null.
     */
    static String printPdf(final String title, final String path) throws Exception {
        java.util.concurrent.FutureTask<String> print = new java.util.concurrent.FutureTask<>(
            new java.util.concurrent.Callable<String>() {
                @Override
                public String call() {
                    if (top == null) {
                        return "no activity is in front to print from";
                    }
                    android.print.PrintManager manager =
                        top.getSystemService(android.print.PrintManager.class);
                    if (manager == null) {
                        return "this device does not print";
                    }
                    try {
                        manager.print(title, new PdfAdapter(title, path), null);
                        return null;
                    } catch (RuntimeException e) {
                        // The title is empty, or the activity is on its way out.
                        return e.toString();
                    }
                }
            });
        // The print UI is opened on the main thread.
        if (RnBridge.main().getLooper().isCurrentThread()) {
            print.run();
        } else {
            RnBridge.main().post(print);
        }
        return print.get();
    }

    /** Streams a finished PDF to the print framework. */
    static final class PdfAdapter extends android.print.PrintDocumentAdapter {
        private final String title;
        private final String path;

        PdfAdapter(String title, String path) {
            this.title = title;
            this.path = path;
        }

        @Override
        public void onLayout(android.print.PrintAttributes old, android.print.PrintAttributes attributes,
                             android.os.CancellationSignal cancel, LayoutResultCallback callback,
                             Bundle extras) {
            callback.onLayoutFinished(new android.print.PrintDocumentInfo.Builder(title)
                .setContentType(android.print.PrintDocumentInfo.CONTENT_TYPE_DOCUMENT).build(), true);
        }

        @Override
        public void onFinish() {
            new File(path).delete();
        }

        @Override
        public void onWrite(android.print.PageRange[] pages, android.os.ParcelFileDescriptor destination,
                            android.os.CancellationSignal cancel, WriteResultCallback callback) {
            try (InputStream in = new java.io.FileInputStream(path);
                 OutputStream out = new FileOutputStream(destination.getFileDescriptor())) {
                byte[] buffer = new byte[8192];
                for (int read; (read = in.read(buffer)) > 0; ) {
                    out.write(buffer, 0, read);
                }
                callback.onWriteFinished(new android.print.PageRange[] {android.print.PageRange.ALL_PAGES});
            } catch (Exception e) {
                callback.onWriteFailed(e.toString());
            }
        }
    }

    // ---- Push: Firebase Cloud Messaging, when the application ships it. ----

    /**
     * The registration token, subscribing to {@code topics}; throws with
     * the reason when FCM is absent or refuses. Called off the main thread
     * (it waits for Google Play services).
     */
    static String pushToken(String[] topics) throws Exception {
        Class<?> messaging;
        try {
            messaging = Class.forName("com.google.firebase.messaging.FirebaseMessaging");
        } catch (ClassNotFoundException e) {
            throw new UnsupportedOperationException("Firebase Cloud Messaging is not in this application: "
                + "add firebase-messaging and its google-services.json to push");
        }
        Object instance = messaging.getMethod("getInstance").invoke(null);
        Class<?> tasks = Class.forName("com.google.android.gms.tasks.Tasks");
        Class<?> task = Class.forName("com.google.android.gms.tasks.Task");
        java.lang.reflect.Method await = tasks.getMethod("await", task);
        for (String topic : topics) {
            await.invoke(null, messaging.getMethod("subscribeToTopic", String.class).invoke(instance, topic));
        }
        return (String) await.invoke(null, messaging.getMethod("getToken").invoke(instance));
    }

    /** Whether Play Billing's library is in this application. */
    static boolean billingPresent() {
        try {
            Class.forName("com.android.billingclient.api.BillingClient");
            return true;
        } catch (ClassNotFoundException e) {
            return false;
        }
    }

    static byte[] drain(InputStream in) throws java.io.IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buffer = new byte[8192];
        for (int read; (read = in.read(buffer)) > 0; ) {
            out.write(buffer, 0, read);
        }
        return out.toByteArray();
    }
}
