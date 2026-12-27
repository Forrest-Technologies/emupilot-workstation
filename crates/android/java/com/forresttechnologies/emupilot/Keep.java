package com.forresttechnologies.emupilot;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;

/** Tells Android, and whoever holds the device, that programs are running, so that they are left alone. */
@SuppressWarnings("restricted") // What newer versions of Java say about loading a library.
public class Keep extends Service {
    private static final String AWAKE = "awake", STOP = "stop";
    private static String text = "";
    private static Keep running;
    private PowerManager.WakeLock awake;

    static {
        System.loadLibrary("emupilot_android");
    }

    /** Ends everything that runs. */
    static native void stopAll();

    /** Android drops the notification while nobody has allowed any, and does not bring it back by itself. */
    static void showAgain() {
        if (running != null) {
            running.getSystemService(NotificationManager.class).notify(1, running.notification());
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        String what = intent == null || intent.getAction() == null ? "" : intent.getAction();
        if (awake == null) {
            PowerManager power = getSystemService(PowerManager.class);
            awake = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "emupilot:programs");
            awake.setReferenceCounted(false);
        }
        running = this;
        if (what.equals(AWAKE)) {
            if (awake.isHeld()) {
                awake.release();
            } else {
                awake.acquire();
            }
        } else if (what.isEmpty() && intent != null) {
            text = intent.getStringExtra("text");
        }
        // Android wants to see this within seconds, whatever comes next.
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(1, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
        } else {
            startForeground(1, notification());
        }
        if (what.equals(STOP) || intent == null) {
            new Thread(() -> {
                stopAll();
                stopSelf();
            }).start();
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        running = null;
        if (awake != null) {
            awake.release();
        }
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    private Notification notification() {
        NotificationManager all = getSystemService(NotificationManager.class);
        NotificationChannel channel =
                new NotificationChannel("running", "Running programs", NotificationManager.IMPORTANCE_LOW);
        channel.setShowBadge(false);
        all.createNotificationChannel(channel);
        Intent open = new Intent(this, Main.class).setFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        String sleep = awake.isHeld() ? "Let the device sleep" : "Stay awake";
        return new Notification.Builder(this, "running")
                .setSmallIcon(getResources().getIdentifier("notice", "drawable", getPackageName()))
                .setContentTitle("EmuPilot")
                .setContentText(awake.isHeld() ? text + " The device stays awake." : text)
                .setOngoing(true)
                .setContentIntent(PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE))
                .addAction(new Notification.Action.Builder(null, sleep, act(AWAKE)).build())
                .addAction(new Notification.Action.Builder(null, "Stop everything", act(STOP)).build())
                .build();
    }

    private PendingIntent act(String what) {
        Intent intent = new Intent(this, Keep.class).setAction(what);
        return PendingIntent.getService(this, 0, intent, PendingIntent.FLAG_IMMUTABLE);
    }
}
