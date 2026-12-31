package so.stencil.platform;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.graphics.drawable.Icon;
import android.net.Uri;
import android.os.Build;
import android.provider.Settings;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.Set;

/**
 * The app's notifications in the system's shade, for native code's Host::notify
 * (notify.rs), and the permission to post them.
 *
 * A notification is tagged with its id, so a later one with the same id replaces
 * it. Tapping it brings the activity forward with an ACTION_OPEN intent; each of
 * its buttons broadcasts ACTION_BUTTON to NotificationReceiver, which leaves the
 * activity where it is. Android 13 asks the user before the first one shows: what
 * is posted while that question is open waits for the answer.
 *
 * The messaging service posts what a host pushed the same way (postPushed), also
 * in a process the system started only for the message: there is no activity then,
 * so nobody to ask, and no native code, so no buttons.
 *
 * Native code posts from its own thread and the answer arrives on the UI thread,
 * hence the lock.
 */
final class StencilNotifications {
    /** The activity's intent for a tapped notification, named by EXTRA_ID. */
    static final String ACTION_OPEN = "so.stencil.platform.action.NOTIFICATION_OPEN";
    /** The receiver's intent for a pressed button: EXTRA_ACTION of EXTRA_ID. */
    static final String ACTION_BUTTON = "so.stencil.platform.action.NOTIFICATION_BUTTON";
    /** The notification's id (String). */
    static final String EXTRA_ID = "so.stencil.platform.extra.NOTIFICATION_ID";
    /** The pressed button's id (String). */
    static final String EXTRA_ACTION = "so.stencil.platform.extra.NOTIFICATION_ACTION";
    /**
     * requestPermissions' code for PERMISSION (camera.rs asks with 1, storage.rs with 2,
     * StencilActivity's capture with 4).
     */
    static final int PERMISSION_REQUEST = 3;

    private static final String PERMISSION = "android.permission.POST_NOTIFICATIONS";
    // Android 13, which made posting a runtime permission.
    private static final int PERMISSION_SDK = 33;
    // Android 12, which added Notification.Action.Builder.setAuthenticationRequired.
    private static final int AUTHENTICATION_SDK = 31;
    // The channel of notifications that name none, labeled as the app.
    private static final String DEFAULT_CHANNEL = "default";
    // The app's drawable for the status bar; without one, the app's icon.
    private static final String ICON = "ic_notification";
    // Intents' data scheme. Extras do not tell two PendingIntents apart; the data
    // (the notification's id, the button's as fragment) does.
    private static final String SCHEME = "stencil-notification";
    // The group of silent posts: a group's child stays quiet when only its summary
    // may alert (as androidx's NotificationCompat.Builder.setSilent does it).
    private static final String SILENT_GROUP = "silent";
    /** The flags of every PendingIntent of the app's notifications. */
    static final int PENDING = PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE;
    /** Dedicated high-importance channel for mirrored Ozon / Yandex Go delivery alerts. */
    static final String DELIVERY_CHANNEL = "tern_g2_delivery";
    static final String DELIVERY_CHANNEL_NAME = "Tern · Доставка";
    private static final String DELIVERY_CHANNEL_DESCRIPTION =
            "Уведомления о курьерах и доставке Ozon и Yandex Go";
    private static final String DELIVERY_TAG_PREFIX = "g2_delivery:";
    private static final String[] NO_ACTIONS = new String[0];
    static final String CHANNEL_NEEDS_YOU = "needs-you";
    static final String CHANNEL_TURNS = "turns";
    private static final String[] OWNER_PRIORITY_CHANNELS = {
            CHANNEL_NEEDS_YOU, CHANNEL_TURNS, DELIVERY_CHANNEL
    };
    private static final String MIGRATION_PREFS = "stencil_notifications_migration";
    private static final String MIGRATION_KEY_PREFIX = "dnd_v1_";
    // Tracks one-shot DND channel migration so we never enter a cyclic delete/recreate loop.
    private static final Set<String> MIGRATED_CHANNELS = new HashSet<>();

    // The permission dialog is open.
    private static boolean asking;
    // The user answered no since the process started.
    private static boolean refused;
    // Posted while asking, by id: shown once the user allows them.
    private static final Map<String, Notification> waiting = new LinkedHashMap<>();

    private StencilNotifications() {}

    // While the app has a live, private route for agent cues, FCM and live
    // updates still replace the same visible cards but must not chime too.
    // Process-only: a cold push must never inherit an abandoned call.
    private static volatile boolean agentRoute;

    static void routeAgentAlerts(boolean routed) {
        agentRoute = routed;
    }

    static boolean quietAgentAlerts() {
        return agentRoute;
    }

    /**
     * Posts a notification, replacing the one with the same {@code id}: whether it
     * shows, or will once the user answers the permission dialog this opens (the
     * first post on Android 13+, with the activity in front). False when the user
     * turned the app's notifications off.
     *
     * {@code subtitle} (null for none) is the sub text beside the app's name and
     * {@code body} expands. Button i is {@code actionLabels[i]}, reported as
     * {@code actionIds[i]}, and with {@code actionUnlock[i]} asks for the device to
     * be unlocked first (Android 12+). {@code silent} posts without sound,
     * vibration or a heads-up. The channel {@code channelId} is created when new,
     * named {@code channelName} and interrupting when {@code urgent}; a null one is
     * the default channel, named after the app.
     */
    static synchronized boolean post(Activity activity, String id, String title, String subtitle,
            String body, String[] actionIds, String[] actionLabels, boolean[] actionUnlock,
            boolean silent, String channelId, String channelName, boolean urgent) {
        NotificationManager manager = activity.getSystemService(NotificationManager.class);
        CharSequence name = channelName;
        if (channelId == null) {
            channelId = DEFAULT_CHANNEL;
            name = activity.getApplicationInfo().loadLabel(activity.getPackageManager());
            urgent = false;
        }
        // The system keeps an existing channel as the user set it up.
        ensureChannel(activity, manager, channel(channelId, name, urgent));
        Notification notification = build(activity, id, title, subtitle, body, actionIds,
                actionLabels, actionUnlock, silent, channelId);

        waiting.remove(id);
        if (manager.areNotificationsEnabled()) {
            manager.notify(id, 0, notification);
            return true;
        }
        if (!ask(activity)) {
            return false;
        }
        waiting.put(id, notification);
        return true;
    }

    /**
     * Posts what a host pushed, replacing the notification with the same {@code id}:
     * whether it shows. False while the app may not post, as only an activity can
     * ask the user. {@code subtitle}, {@code body} and {@code urgent} are post's.
     *
     * The fixed FCM channels use their current resource labels. Re-registering
     * them updates their display text after a locale change, not user settings.
     */
    static synchronized boolean postPushed(Context context, String id, String title,
            String subtitle, String body, String channelId, String channelName,
            String description, boolean urgent) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (!manager.areNotificationsEnabled()) {
            return false;
        }
        NotificationChannel channel = channel(channelId, channelName, urgent);
        channel.setDescription(description);
        ensureChannel(context, manager, channel);
        waiting.remove(id);
        manager.notify(id, 0, build(context, id, title, subtitle, body, NO_ACTIONS, NO_ACTIONS,
                new boolean[0], quietAgentAlerts(), channelId));
        return true;
    }

    static boolean isOwnerPriorityChannel(String id) {
        return CHANNEL_NEEDS_YOU.equals(id) || CHANNEL_TURNS.equals(id) || DELIVERY_CHANNEL.equals(id);
    }

    /**
     * Pure decision rule for controlled one-shot DND channel migration:
     * migrate ONLY when an existing priority channel lacks IMPORTANCE_HIGH or
     * canBypassDnd(), DND policy access is granted, and one-shot migration has
     * not already run for that channel. Never deletes channels cyclically.
     */
    static boolean shouldRunOneShotMigration(
            boolean isPriority,
            boolean exists,
            boolean canBypassDnd,
            int importance,
            boolean policyGranted,
            boolean alreadyMigrated) {
        if (!isPriority || !exists || !policyGranted || alreadyMigrated) {
            return false;
        }
        return !canBypassDnd || importance < NotificationManager.IMPORTANCE_HIGH;
    }

    private static boolean isChannelMigrated(Context context, String channelId) {
        synchronized (MIGRATED_CHANNELS) {
            if (MIGRATED_CHANNELS.contains(channelId)) {
                return true;
            }
        }
        if (context != null) {
            try {
                SharedPreferences sp = context.getSharedPreferences(
                        MIGRATION_PREFS, Context.MODE_PRIVATE);
                if (sp.getBoolean(MIGRATION_KEY_PREFIX + channelId, false)) {
                    synchronized (MIGRATED_CHANNELS) {
                        MIGRATED_CHANNELS.add(channelId);
                    }
                    return true;
                }
            } catch (RuntimeException ignored) {
            }
        }
        return false;
    }

    private static void markChannelMigrated(Context context, String channelId) {
        synchronized (MIGRATED_CHANNELS) {
            MIGRATED_CHANNELS.add(channelId);
        }
        if (context != null) {
            try {
                SharedPreferences sp = context.getSharedPreferences(
                        MIGRATION_PREFS, Context.MODE_PRIVATE);
                sp.edit().putBoolean(MIGRATION_KEY_PREFIX + channelId, true).apply();
            } catch (RuntimeException ignored) {
            }
        }
    }

    private static NotificationChannel channel(String id, CharSequence name, boolean urgent) {
        boolean priority = isOwnerPriorityChannel(id);
        NotificationChannel ch = new NotificationChannel(id, name, (urgent || priority)
                ? NotificationManager.IMPORTANCE_HIGH : NotificationManager.IMPORTANCE_DEFAULT);
        if (priority) {
            ch.setBypassDnd(true);
        }
        return ch;
    }

    /**
     * Ensures {@code channel} exists without touching global DND ({@code zen_mode}).
     * For owner priority channels, performs at most a single controlled migration when
     * an existing channel actually lacks IMPORTANCE_HIGH or canBypassDnd() and DND
     * policy access is granted, then verifies the post-creation channel state.
     */
    private static boolean ensureChannel(
            Context context, NotificationManager manager, NotificationChannel channel) {
        String id = channel.getId();
        boolean priority = isOwnerPriorityChannel(id);
        if (priority) {
            NotificationChannel existing = manager.getNotificationChannel(id);
            if (existing != null) {
                boolean policyGranted = manager.isNotificationPolicyAccessGranted();
                boolean alreadyMigrated = isChannelMigrated(context, id);
                if (shouldRunOneShotMigration(
                        true,
                        true,
                        existing.canBypassDnd(),
                        existing.getImportance(),
                        policyGranted,
                        alreadyMigrated)) {
                    markChannelMigrated(context, id);
                    manager.deleteNotificationChannel(id);
                }
            }
        }
        manager.createNotificationChannel(channel);
        if (!priority) {
            return true;
        }
        NotificationChannel verified = manager.getNotificationChannel(id);
        return verified != null
                && verified.getImportance() >= NotificationManager.IMPORTANCE_HIGH
                && verified.canBypassDnd();
    }

    private static String defaultPriorityChannelName(String id) {
        if (CHANNEL_NEEDS_YOU.equals(id)) return "Нужен ответ";
        if (CHANNEL_TURNS.equals(id)) return "Ход завершён";
        return DELIVERY_CHANNEL_NAME;
    }

    /**
     * Ensures all owner priority channels ({@code needs-you}, {@code turns},
     * {@code tern_g2_delivery}) exist with IMPORTANCE_HIGH and Bypass DND without
     * altering global DND state.
     */
    static synchronized void ensurePriorityChannels(Context context) {
        if (context == null) return;
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager == null) return;
        for (String id : OWNER_PRIORITY_CHANNELS) {
            NotificationChannel ch = channel(id, defaultPriorityChannelName(id), true);
            if (DELIVERY_CHANNEL.equals(id)) {
                ch.setDescription(DELIVERY_CHANNEL_DESCRIPTION);
            }
            ensureChannel(context, manager, ch);
        }
    }

    /** True when the user has granted Notification Policy (DND override) access. */
    static boolean dndPolicyGranted(Context context) {
        if (context == null) return false;
        try {
            NotificationManager manager = context.getSystemService(NotificationManager.class);
            return manager != null && manager.isNotificationPolicyAccessGranted();
        } catch (RuntimeException ignored) {
            return false;
        }
    }

    /** True when {@code channelId} exists with IMPORTANCE_HIGH and canBypassDnd(). */
    static boolean isPriorityChannelReady(Context context, String channelId) {
        if (context == null || channelId == null) return false;
        try {
            NotificationManager manager = context.getSystemService(NotificationManager.class);
            if (manager == null) return false;
            NotificationChannel ch = manager.getNotificationChannel(channelId);
            return ch != null
                    && ch.getImportance() >= NotificationManager.IMPORTANCE_HIGH
                    && ch.canBypassDnd();
        } catch (RuntimeException ignored) {
            return false;
        }
    }

    /**
     * True when notifications are enabled and all three owner priority channels
     * ({@code needs-you}, {@code turns}, {@code tern_g2_delivery}) actually have
     * IMPORTANCE_HIGH and {@code canBypassDnd() == true}.
     */
    static synchronized boolean channelsBypassDndReady(Context context) {
        if (context == null) return false;
        try {
            NotificationManager manager = context.getSystemService(NotificationManager.class);
            if (manager == null || !manager.areNotificationsEnabled()) return false;
            ensurePriorityChannels(context);
            for (String id : OWNER_PRIORITY_CHANNELS) {
                NotificationChannel ch = manager.getNotificationChannel(id);
                if (ch == null
                        || ch.getImportance() < NotificationManager.IMPORTANCE_HIGH
                        || !ch.canBypassDnd()) {
                    return false;
                }
            }
            return true;
        } catch (RuntimeException ignored) {
            return false;
        }
    }

    /** True when TelegramNoticeService is enabled in Android Notification Listener settings. */
    static boolean listenerEnabled(Context context) {
        if (context == null) return false;
        try {
            ContentResolver cr = context.getContentResolver();
            if (cr == null) return false;
            String flat = Settings.Secure.getString(cr, "enabled_notification_listeners");
            return TelegramNoticeService.isEnabledInSetting(flat, context.getPackageName());
        } catch (RuntimeException ignored) {
            return false;
        }
    }

    /** True when system notifications are enabled for the app. */
    static boolean notificationsEnabled(Context context) {
        if (context == null) return false;
        try {
            NotificationManager manager = context.getSystemService(NotificationManager.class);
            return manager != null && manager.areNotificationsEnabled();
        } catch (RuntimeException ignored) {
            return false;
        }
    }

    /**
     * The notification {@code id} for the channel {@code channelId}, as post
     * describes it. A tap opens StencilActivity, started when the process has none.
     */
    private static Notification build(Context context, String id, String title, String subtitle,
            String body, String[] actionIds, String[] actionLabels, boolean[] actionUnlock,
            boolean silent, String channelId) {
        Intent open = new Intent(ACTION_OPEN, identity(id, null), context, StencilActivity.class)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra(EXTRA_ID, id);
        Notification.Builder builder = new Notification.Builder(context, channelId)
                .setSmallIcon(icon(context))
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(new Notification.BigTextStyle().bigText(body))
                .setShowWhen(true)
                .setAutoCancel(true)
                .setContentIntent(PendingIntent.getActivity(context, 0, open, PENDING));
        if (subtitle != null) {
            builder.setSubText(subtitle);
        }
        if (silent) {
            builder.setGroup(SILENT_GROUP).setGroupAlertBehavior(Notification.GROUP_ALERT_SUMMARY);
        }
        for (int i = 0; i < actionIds.length; i++) {
            Intent press = new Intent(ACTION_BUTTON, identity(id, actionIds[i]), context,
                    NotificationReceiver.class)
                    .putExtra(EXTRA_ID, id)
                    .putExtra(EXTRA_ACTION, actionIds[i]);
            Notification.Action.Builder action = new Notification.Action.Builder((Icon) null,
                    actionLabels[i], PendingIntent.getBroadcast(context, 0, press, PENDING));
            if (actionUnlock[i] && Build.VERSION.SDK_INT >= AUTHENTICATION_SDK) {
                action.setAuthenticationRequired(true);
            }
            builder.addAction(action.build());
        }
        return builder.build();
    }

    /** Takes the notification {@code id} out of the shade, or out of those waiting. */
    static synchronized void remove(Context context, String id) {
        waiting.remove(id);
        context.getSystemService(NotificationManager.class).cancel(id, 0);
    }

    /** Stable notification tag for a mirrored delivery alert derived from {@code noticeId}. */
    static String deliveryMirrorTag(String noticeId) {
        return DELIVERY_TAG_PREFIX + (noticeId == null ? "" : noticeId);
    }

    /**
     * Posts or updates a high-importance mirror notification on {@link #DELIVERY_CHANNEL}
     * for a filtered Ozon / Yandex Go delivery event. Never persists text or logs contents.
     */
    static synchronized boolean postDeliveryMirror(
            Context context,
            String noticeId,
            String title,
            String body,
            PendingIntent contentIntent) {
        if (context == null || noticeId == null || noticeId.isEmpty()) {
            return false;
        }
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager == null || !manager.areNotificationsEnabled()) {
            return false;
        }
        NotificationChannel channel = channel(DELIVERY_CHANNEL, DELIVERY_CHANNEL_NAME, true);
        channel.setDescription(DELIVERY_CHANNEL_DESCRIPTION);
        ensureChannel(context, manager, channel);

        String tag = deliveryMirrorTag(noticeId);
        PendingIntent tapIntent = contentIntent;
        if (tapIntent == null) {
            Intent open = new Intent(ACTION_OPEN, identity(tag, null), context, StencilActivity.class)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    .putExtra(EXTRA_ID, tag);
            tapIntent = PendingIntent.getActivity(context, 0, open, PENDING);
        }

        Notification notification = new Notification.Builder(context, DELIVERY_CHANNEL)
                .setSmallIcon(icon(context))
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(new Notification.BigTextStyle().bigText(body))
                .setCategory(Notification.CATEGORY_STATUS)
                .setShowWhen(true)
                .setAutoCancel(true)
                .setOnlyAlertOnce(true)
                .setContentIntent(tapIntent)
                .build();
        manager.notify(tag, 0, notification);
        return true;
    }

    /** Cancels the delivery mirror notification previously posted for {@code noticeId}. */
    static synchronized void cancelDeliveryMirror(Context context, String noticeId) {
        if (context == null || noticeId == null || noticeId.isEmpty()) {
            return;
        }
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager != null) {
            manager.cancel(deliveryMirrorTag(noticeId), 0);
        }
    }

    /** Asks the user to allow notifications ahead of the first one, unless answered. */
    static synchronized void request(Activity activity) {
        if (!activity.getSystemService(NotificationManager.class).areNotificationsEnabled()) {
            ask(activity);
        }
    }

    /**
     * The answer to PERMISSION_REQUEST (UI thread): what waited shows when the user
     * allowed it and is dropped otherwise. No results at all is a dialog the system
     * took away, not a refusal.
     */
    static synchronized void answered(Context context, int[] results) {
        boolean granted = results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED;
        asking = false;
        refused = results.length > 0 && !granted;
        if (granted) {
            NotificationManager manager = context.getSystemService(NotificationManager.class);
            for (Map.Entry<String, Notification> entry : waiting.entrySet()) {
                manager.notify(entry.getKey(), 0, entry.getValue());
            }
        }
        waiting.clear();
    }

    /**
     * Whether an answer is on its way: opens the permission dialog unless it is
     * open. Not on Android 12 and older, which have none; not once the user
     * refused (in this process, or once before it: the system then wants a
     * rationale first); not while the activity is out of focus, where the system
     * would show no dialog.
     */
    private static boolean ask(Activity activity) {
        if (asking) {
            return true;
        }
        if (Build.VERSION.SDK_INT < PERMISSION_SDK || refused || !activity.hasWindowFocus()
                || activity.shouldShowRequestPermissionRationale(PERMISSION)) {
            return false;
        }
        asking = true;
        activity.runOnUiThread(() ->
                activity.requestPermissions(new String[] {PERMISSION}, PERMISSION_REQUEST));
        return true;
    }

    /**
     * The data that tells the intent of the notification {@code id}, or of its
     * button {@code action}, from every other one.
     */
    static Uri identity(String id, String action) {
        return Uri.fromParts(SCHEME, id, action);
    }

    /** The status bar icon of the app's notifications. */
    static int icon(Context context) {
        int icon = context.getResources().getIdentifier(ICON, "drawable", context.getPackageName());
        return icon != 0 ? icon : context.getApplicationInfo().icon;
    }
}
