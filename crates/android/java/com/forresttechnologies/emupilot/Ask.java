package com.forresttechnologies.emupilot;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.hardware.Sensor;
import android.hardware.SensorEvent;
import android.hardware.SensorEventListener;
import android.hardware.SensorManager;
import android.location.Location;
import android.location.LocationManager;
import android.net.Uri;
import android.os.Build;
import android.os.CancellationSignal;
import android.provider.DocumentsContract;
import android.speech.tts.TextToSpeech;
import android.speech.tts.UtteranceProgressListener;
import java.util.Locale;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;

/** What Android answers with a call into an object, which only Java can make. All of it waits for that. */
final class Ask {
    private static TextToSpeech voice;

    private Ask() {}

    /** Says something aloud, in a language such as 'nb-NO' or in that of the device. */
    static synchronized void speak(Context context, String text, String language) throws Exception {
        if (voice == null) {
            CompletableFuture<Integer> ready = new CompletableFuture<>();
            TextToSpeech made = new TextToSpeech(context, ready::complete);
            if (ready.get(15, TimeUnit.SECONDS) != TextToSpeech.SUCCESS) {
                made.shutdown();
                throw new IllegalStateException("This device has nothing that can speak.");
            }
            voice = made;
        }
        Locale wanted = language.isEmpty() ? Locale.getDefault() : Locale.forLanguageTag(language);
        if (voice.setLanguage(wanted) < TextToSpeech.LANG_AVAILABLE) {
            throw new IllegalArgumentException("This device has no voice for " + wanted.toLanguageTag() + ".");
        }
        CompletableFuture<Boolean> done = new CompletableFuture<>();
        voice.setOnUtteranceProgressListener(new UtteranceProgressListener() {
            @Override
            public void onStart(String id) {}

            @Override
            public void onDone(String id) {
                done.complete(true);
            }

            @Override
            @SuppressWarnings("deprecation")
            public void onError(String id) {
                done.complete(false);
            }
        });
        boolean begun = voice.speak(text, TextToSpeech.QUEUE_FLUSH, null, "emupilot") == TextToSpeech.SUCCESS;
        if (!begun || !done.get(10, TimeUnit.MINUTES)) {
            throw new IllegalStateException("The voice of this device did not say it.");
        }
    }

    /** What a sensor measures now. */
    static float[] sense(Context context, Sensor sensor) throws Exception {
        SensorManager sensors = context.getSystemService(SensorManager.class);
        CompletableFuture<float[]> values = new CompletableFuture<>();
        SensorEventListener listener = new SensorEventListener() {
            @Override
            public void onSensorChanged(SensorEvent event) {
                values.complete(event.values.clone());
            }

            @Override
            public void onAccuracyChanged(Sensor sensor, int accuracy) {}
        };
        if (!sensors.registerListener(listener, sensor, SensorManager.SENSOR_DELAY_UI)) {
            throw new IllegalStateException("Android does not let the app use this sensor.");
        }
        try {
            return values.get(5, TimeUnit.SECONDS);
        } catch (TimeoutException e) {
            throw new IllegalStateException("The sensor has nothing to say now. Some only do when something changes.");
        } finally {
            sensors.unregisterListener(listener);
        }
    }

    /** Where the device is, or where it was last when it cannot find out within some seconds. May be null. */
    static Location locate(Context context, String way, long seconds) throws Exception {
        LocationManager places = context.getSystemService(LocationManager.class);
        Location last = places.getLastKnownLocation(way);
        if (Build.VERSION.SDK_INT < 30 || seconds == 0) {
            return last;
        }
        CompletableFuture<Location> found = new CompletableFuture<>();
        CancellationSignal enough = new CancellationSignal();
        places.getCurrentLocation(way, enough, Runnable::run, found::complete);
        try {
            Location now = found.get(seconds, TimeUnit.SECONDS);
            return now == null ? last : now;
        } catch (TimeoutException e) {
            enough.cancel();
            return last;
        }
    }

    /** Gives a file of a space to another app that somebody chooses, to look at it or to do with it what that app does. */
    static void share(Context context, String id, boolean view) {
        Uri uri = DocumentsContract.buildDocumentUri(context.getPackageName() + ".files", id);
        String kind = context.getContentResolver().getType(uri);
        if (kind == null || kind.equals(DocumentsContract.Document.MIME_TYPE_DIR)) {
            throw new IllegalArgumentException(id.substring(id.indexOf('/', 1)) + " is no file in that space.");
        }
        Intent intent = view
                ? new Intent(Intent.ACTION_VIEW).setDataAndType(uri, kind)
                : new Intent(Intent.ACTION_SEND).setType(kind).putExtra(Intent.EXTRA_STREAM, uri);
        intent.setClipData(ClipData.newRawUri("", uri));
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        int flags = Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_GRANT_READ_URI_PERMISSION;
        context.startActivity(Intent.createChooser(intent, null).addFlags(flags));
    }

    /** Shows a notification. One with the same number takes the place of the one before. */
    static void tell(Context context, String title, String text, int number) {
        NotificationManager all = context.getSystemService(NotificationManager.class);
        if (!all.areNotificationsEnabled()) {
            throw new IllegalStateException("Notifications of EmuPilot are turned off in the settings of Android.");
        }
        all.createNotificationChannel(new NotificationChannel(
                "told", "From programs and agents", NotificationManager.IMPORTANCE_DEFAULT));
        Intent open = new Intent(context, Main.class).setFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        all.notify("told", number, new Notification.Builder(context, "told")
                .setSmallIcon(context.getResources().getIdentifier("notice", "drawable", context.getPackageName()))
                .setContentTitle(title)
                .setContentText(text)
                .setStyle(new Notification.BigTextStyle().bigText(text))
                .setAutoCancel(true)
                .setContentIntent(PendingIntent.getActivity(context, 0, open, PendingIntent.FLAG_IMMUTABLE))
                .build());
    }
}
