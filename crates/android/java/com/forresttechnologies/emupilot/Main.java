package com.forresttechnologies.emupilot;

import android.app.NativeActivity;
import android.content.Intent;
import android.os.Bundle;
import android.view.ViewGroup;
import android.view.WindowManager.LayoutParams;

/** The window of the app. Everything in it is drawn and decided in Rust. */
public class Main extends NativeActivity {
    private Letters letters;
    private static final int PICK_IMAGE = 17;

    private Runnable removeBack;

    /** Only intercept system Back while the app has somewhere to go. */
    public void handleBack(boolean enabled) {
        runOnUiThread(() -> {
            if (isDestroyed()) return;
            if (enabled && removeBack == null) {
                removeBack = Back.register(this);
            } else if (!enabled && removeBack != null) {
                removeBack.run();
                removeBack = null;
            }
        });
    }

    // Keep API 33 types out of the activity on older devices.
    private static final class Back {
        static Runnable register(Main activity) {
            android.window.OnBackInvokedDispatcher dispatcher = activity.getOnBackInvokedDispatcher();
            android.window.OnBackInvokedCallback callback = Letters::back;
            dispatcher.registerOnBackInvokedCallback(android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, callback);
            return () -> dispatcher.unregisterOnBackInvokedCallback(callback);
        }
    }

    @Override
    protected void onDestroy() {
        if (removeBack != null) removeBack.run();
        super.onDestroy();
    }

    public void downloadRelease(String url) {
        runOnUiThread(() -> {
            try {
                startActivity(new Intent(Intent.ACTION_VIEW, android.net.Uri.parse(url)));
            } catch (android.content.ActivityNotFoundException missing) {
                android.widget.Toast.makeText(this, "Open EmuPilot releases in a browser.", android.widget.Toast.LENGTH_LONG).show();
            }
        });
    }

    public void pickImage() {
        runOnUiThread(() -> {
            Intent pick = new Intent(Intent.ACTION_OPEN_DOCUMENT)
                    .addCategory(Intent.CATEGORY_OPENABLE).setType("*/*");
            try {
                startActivityForResult(pick, PICK_IMAGE);
            } catch (android.content.ActivityNotFoundException missing) {
                android.widget.Toast.makeText(this, "Share a disk or ISO from Files.", android.widget.Toast.LENGTH_LONG).show();
            }
        });
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request == PICK_IMAGE && result == RESULT_OK && data != null && data.getData() != null) {
            setIntent(new Intent(Intent.ACTION_VIEW, data.getData())
                    .putExtra("emupilot.pick", java.util.UUID.randomUUID().toString()));
            Letters.look();
        }
    }

    @Override
    @SuppressWarnings("deprecation")
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        // Above, Android decided to show the keyboard whenever there is something that takes letters.
        getWindow().setSoftInputMode(LayoutParams.SOFT_INPUT_STATE_HIDDEN | LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
        letters = new Letters(this);
        addContentView(letters, new ViewGroup.LayoutParams(1, 1));
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        Letters.look();
    }

    /** Shows the keyboard of the device, or hides it. */
    public void keyboard(boolean show) {
        runOnUiThread(() -> letters.keyboard(show));
    }

    /** Asks for something that Android leaves to the person in front of it. */
    public void ask(String... permissions) {
        runOnUiThread(() -> requestPermissions(permissions, 1));
    }

    @Override
    public void onRequestPermissionsResult(int request, String[] permissions, int[] results) {
        Keep.showAgain();
    }
}
