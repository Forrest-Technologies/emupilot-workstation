package com.forresttechnologies.emupilot;

import android.accessibilityservice.AccessibilityService;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;

/** What agents do and ask, among the notifications of Android, for when nobody looks at the app. */
@SuppressWarnings("restricted") // What newer versions of Java say about loading a library.
public class Notices extends BroadcastReceiver {
    private static final String TAG = "agents";
    private static final int QUESTION = 1, WORK = 2;
    /** Milliseconds that the notifications need to leave the screen. */
    private static final int LEAVES = 500;

    static {
        System.loadLibrary("emupilot_android");
    }

    /** Somebody touched a button: allow, refuse, take or back. */
    static native void said(String what, long question);

    @Override
    @SuppressWarnings("deprecation")
    public void onReceive(Context context, Intent intent) {
        String what = intent.getAction();
        long question = intent.getLongExtra("question", 0);
        if (!what.equals("allow")) {
            said(what, question);
            return;
        }
        // Whoever was allowed to see the screen or to touch it means what is below the notifications.
        AccessibilityService hands = Hands.self;
        if (Build.VERSION.SDK_INT < 31) {
            context.sendBroadcast(new Intent(Intent.ACTION_CLOSE_SYSTEM_DIALOGS));
        } else if (hands != null) {
            hands.performGlobalAction(AccessibilityService.GLOBAL_ACTION_DISMISS_NOTIFICATION_SHADE);
        }
        PendingResult rest = goAsync();
        new Handler(Looper.getMainLooper()).postDelayed(() -> {
            said(what, question);
            rest.finish();
        }, LEAVES);
    }

    /**
     * Asks whether an agent may do something. Without a title there is nothing to ask any more. What is too long to be
     * read here is only allowed in the app.
     */
    static void ask(Context context, long question, String title, String text, boolean allows) {
        NotificationManager all = context.getSystemService(NotificationManager.class);
        if (title == null) {
            all.cancel(TAG, QUESTION);
            return;
        }
        all.createNotificationChannel(new NotificationChannel(
                "questions", "Questions of agents", NotificationManager.IMPORTANCE_HIGH));
        Notification.Builder notice = builder(context, "questions", title, text)
                .setStyle(new Notification.BigTextStyle().bigText(text))
                .setCategory(Notification.CATEGORY_CALL)
                // Otherwise Android puts it together with the others, and hides its buttons.
                .setGroup("questions")
                .addAction(button(context, "refuse", "Don't allow", question));
        if (allows) {
            notice.addAction(button(context, "allow", "Allow once", question));
        }
        all.notify(TAG, QUESTION, notice.build());
    }

    /** Says what an agent does, with a way to take over. Without a text there is nothing to say any more. */
    static void work(Context context, String text, boolean taken) {
        NotificationManager all = context.getSystemService(NotificationManager.class);
        if (text == null) {
            all.cancel(TAG, WORK);
            return;
        }
        NotificationChannel channel =
                new NotificationChannel("work", "Agents at work", NotificationManager.IMPORTANCE_LOW);
        channel.setShowBadge(false);
        all.createNotificationChannel(channel);
        all.notify(TAG, WORK, builder(context, "work", taken ? "You have control" : "An agent uses this device", text)
                .setOngoing(true)
                .addAction(button(context, taken ? "back" : "take", taken ? "Hand back" : "Take control", 0))
                .build());
    }

    private static Notification.Builder builder(Context context, String channel, String title, String text) {
        Intent open = new Intent(context, Main.class).setFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        return new Notification.Builder(context, channel)
                .setSmallIcon(context.getResources().getIdentifier("notice", "drawable", context.getPackageName()))
                .setContentTitle(title)
                .setContentText(text)
                .setOnlyAlertOnce(true)
                .setContentIntent(PendingIntent.getActivity(context, 0, open, PendingIntent.FLAG_IMMUTABLE));
    }

    private static Notification.Action button(Context context, String what, String label, long question) {
        Intent intent = new Intent(context, Notices.class).setAction(what).putExtra("question", question);
        // Each question has buttons of its own, so that a late touch does not answer the next one.
        PendingIntent act = PendingIntent.getBroadcast(context, (int) question, intent, PendingIntent.FLAG_IMMUTABLE);
        Notification.Action.Builder button = new Notification.Action.Builder(null, label, act);
        if (Build.VERSION.SDK_INT >= 31) {
            // Whoever finds the device locked must not allow anything.
            button.setAuthenticationRequired(what.equals("allow") || what.equals("back"));
        }
        return button.build();
    }
}
