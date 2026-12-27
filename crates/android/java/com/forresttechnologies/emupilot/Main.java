package com.forresttechnologies.emupilot;

import android.app.NativeActivity;
import android.content.Intent;
import android.os.Bundle;
import android.view.ViewGroup;
import android.view.WindowManager.LayoutParams;

/** The window of the app. Everything in it is drawn and decided in Rust. */
public class Main extends NativeActivity {
    private Letters letters;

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
