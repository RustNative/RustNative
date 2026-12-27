package dev.rustnative.android;

import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProvider;
import android.content.ComponentName;
import android.content.Context;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.widget.RemoteViews;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * A home-screen widget (`[[android.widgets]]`): its content is what the
 * application last sent (`SurfaceCommand::UpdateWidget`), kept in
 * preferences so the launcher can redraw it while the application is not
 * running. A tap on it, or on one of its actions, opens the application
 * with the action, which arrives as `Event::SurfaceAction`.
 *
 * <p>Each declared widget is one of the slot subclasses, named in the
 * manifest with its id as meta-data ({@code dev.rustnative.surface}).
 */
public class RnWidgetProvider extends AppWidgetProvider {
    public static class Slot0 extends RnWidgetProvider {}
    public static class Slot1 extends RnWidgetProvider {}
    public static class Slot2 extends RnWidgetProvider {}
    public static class Slot3 extends RnWidgetProvider {}

    static final Class<?>[] SLOTS = {Slot0.class, Slot1.class, Slot2.class, Slot3.class};

    private static SharedPreferences store(Context context) {
        return context.getSharedPreferences("rustnative.widgets", Context.MODE_PRIVATE);
    }

    /** A slot's surface id, from its manifest meta-data (null: undeclared). */
    static String surfaceOf(Context context, ComponentName component, boolean service) {
        try {
            PackageManager manager = context.getPackageManager();
            android.content.pm.PackageItemInfo info = service
                ? manager.getServiceInfo(component, PackageManager.GET_META_DATA)
                : manager.getReceiverInfo(component, PackageManager.GET_META_DATA);
            return info.metaData == null ? null : info.metaData.getString("dev.rustnative.surface");
        } catch (PackageManager.NameNotFoundException e) {
            return null;
        }
    }

    /** Stores widget {@code id}'s content and redraws every placed instance. False: undeclared. */
    static boolean update(Context context, String id, String title, String[] lines, String[] actions) {
        store(context).edit().putString(id, encode(title, lines, actions)).apply();
        for (Class<?> slot : SLOTS) {
            ComponentName component = new ComponentName(context, slot);
            if (id.equals(surfaceOf(context, component, false))) {
                AppWidgetManager manager = AppWidgetManager.getInstance(context);
                for (int widget : manager.getAppWidgetIds(component)) {
                    manager.updateAppWidget(widget, render(context, id));
                }
                return true;
            }
        }
        return false;
    }

    /**
     * What a widget shows, as it is stored: a JSON object with
     * {@code title}, {@code lines}, and {@code actions} (an array of
     * {@code [id, label]}), so no text can be taken for structure (L6-F36).
     */
    static String encode(String title, String[] lines, String[] actions) {
        JSONArray pairs = new JSONArray();
        for (int i = 0; i + 1 < actions.length; i += 2) {
            pairs.put(new JSONArray().put(actions[i]).put(actions[i + 1]));
        }
        try {
            return new JSONObject().put("title", title)
                .put("lines", new JSONArray(java.util.Arrays.asList(lines)))
                .put("actions", pairs).toString();
        } catch (JSONException impossible) {
            // `put` refuses only a null name or a number that is not finite.
            throw new IllegalStateException(impossible);
        }
    }

    /**
     * What {@link #encode} stored. Before L6-F36 the fields were joined by
     * U+0001 and their items by U+0002; JSON never holds a raw control
     * character, so a value with one is an older version's.
     */
    static JSONObject decode(String stored) {
        try {
            if (stored == null) {
                return new JSONObject();
            }
            if (stored.indexOf('\u0001') < 0) {
                return new JSONObject(stored);
            }
            String[] fields = stored.split("\u0001", -1);
            return new JSONObject(encode(fields[0], items(fields, 1), items(fields, 2)));
        } catch (JSONException damaged) {
            return new JSONObject();
        }
    }

    private static String[] items(String[] fields, int index) {
        return index < fields.length && !fields[index].isEmpty()
            ? fields[index].split("\u0002", -1) : new String[0];
    }

    /** What widget {@code id} shows, as stored (tests read it back). */
    static String content(Context context, String id) {
        return store(context).getString(id, null);
    }

    /** The views widget {@code id} shows. */
    static RemoteViews render(Context context, String id) {
        int layout = context.getResources().getIdentifier("rn_widget", "layout", context.getPackageName());
        RemoteViews views = new RemoteViews(context.getPackageName(), layout);
        int root = android.R.id.background;
        views.removeAllViews(root);
        JSONObject content = decode(content(context, id));
        views.addView(root, text(context, content.optString("title"), 16));
        JSONArray lines = content.optJSONArray("lines");
        for (int i = 0; lines != null && i < lines.length(); i++) {
            views.addView(root, text(context, lines.optString(i), 13));
        }
        JSONArray actions = content.optJSONArray("actions");
        for (int i = 0; actions != null && i < actions.length(); i++) {
            JSONArray action = actions.optJSONArray(i);
            if (action == null) {
                continue;
            }
            RemoteViews button = text(context, action.optString(1), 14);
            button.setOnClickPendingIntent(android.R.id.text1,
                RnSurfaceActivity.pending(context, "widget", id + "/" + action.optString(0)));
            views.addView(root, button);
        }
        views.setOnClickPendingIntent(root, RnSurfaceActivity.pending(context, "widget", id));
        return views;
    }

    private static RemoteViews text(Context context, String value, float size) {
        RemoteViews line = new RemoteViews(context.getPackageName(), android.R.layout.simple_list_item_1);
        line.setTextViewText(android.R.id.text1, value);
        line.setTextViewTextSize(android.R.id.text1, android.util.TypedValue.COMPLEX_UNIT_SP, size);
        return line;
    }

    @Override
    public void onUpdate(Context context, AppWidgetManager manager, int[] widgets) {
        RnServices.init(context);
        String id = surfaceOf(context, new ComponentName(context, getClass()), false);
        if (id == null) {
            return;
        }
        for (int widget : widgets) {
            manager.updateAppWidget(widget, render(context, id));
        }
    }
}
