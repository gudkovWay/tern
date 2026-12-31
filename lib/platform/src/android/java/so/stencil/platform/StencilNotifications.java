package so.stencil.platform;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.drawable.Icon;
import android.net.Uri;
import android.os.Build;
import java.util.LinkedHashMap;
import java.util.Map;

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
        ensureChannel(manager, channel(channelId, name, urgent));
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
        ensureChannel(manager, channel);
        waiting.remove(id);
        manager.notify(id, 0, build(context, id, title, subtitle, body, NO_ACTIONS, NO_ACTIONS,
                new boolean[0], quietAgentAlerts(), channelId));
        return true;
    }

    private static boolean isOwnerPriorityChannel(String id) {
        return "needs-you".equals(id) || "turns".equals(id) || DELIVERY_CHANNEL.equals(id);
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

    private static void ensureChannel(NotificationManager manager, NotificationChannel channel) {
        if (isOwnerPriorityChannel(channel.getId())) {
            NotificationChannel existing = manager.getNotificationChannel(channel.getId());
            if (existing != null && !existing.canBypassDnd() && manager.isNotificationPolicyAccessGranted()) {
                manager.deleteNotificationChannel(channel.getId());
            }
        }
        manager.createNotificationChannel(channel);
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
        ensureChannel(manager, channel);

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
