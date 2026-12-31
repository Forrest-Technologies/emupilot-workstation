package com.forresttechnologies.emupilot;

import android.accessibilityservice.AccessibilityService;
import android.accessibilityservice.GestureDescription;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.Path;
import android.graphics.Rect;
import android.os.Build;
import android.os.Bundle;
import android.view.Display;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Lets agents see and use the screen without the rights of adb, once somebody allowed that in the settings of Android.
 * What is done with it is decided in Rust.
 */
public class Hands extends AccessibilityService {
    /** The one that Android started, if it is allowed. */
    public static volatile Hands self;

    @Override
    protected void onServiceConnected() {
        self = this;
    }

    @Override
    public boolean onUnbind(Intent intent) {
        self = null;
        return super.onUnbind(intent);
    }

    @Override
    public void onAccessibilityEvent(AccessibilityEvent event) {}

    @Override
    public void onInterrupt() {}

    /** What is on the screen. Android has this since version 11, and only for a few pictures a second. */
    public int[] picture(int width, int height) throws Exception {
        CompletableFuture<ScreenshotResult> picture = new CompletableFuture<>();
        takeScreenshot(Display.DEFAULT_DISPLAY, Runnable::run, new TakeScreenshotCallback() {
            @Override
            public void onSuccess(ScreenshotResult result) {
                if (!picture.complete(result)) result.getHardwareBuffer().close();
            }

            @Override
            public void onFailure(int error) {
                picture.completeExceptionally(new IllegalStateException("Android gave no picture (" + error + ")."));
            }
        });
        ScreenshotResult result;
        try {
            result = picture.get(10, TimeUnit.SECONDS);
        } catch (Exception e) {
            // Close a result racing the timeout. Later deliveries close in onSuccess.
            if (!picture.cancel(false)) picture.thenAccept(late -> late.getHardwareBuffer().close());
            throw e;
        }
        try (android.hardware.HardwareBuffer buffer = result.getHardwareBuffer()) {
            if (buffer.getWidth() != width || buffer.getHeight() != height)
                throw new IllegalStateException("Screen size changed during capture.");
            Bitmap shared = Bitmap.wrapHardwareBuffer(buffer, result.getColorSpace());
            if (shared == null) throw new IllegalStateException("Unsupported screen format.");
            Bitmap copy;
            try {
                copy = shared.copy(Bitmap.Config.ARGB_8888, false);
            } finally {
                shared.recycle();
            }
            if (copy == null) throw new IllegalStateException("Could not copy screen.");
            try {
                int[] pixels = new int[width * height];
                copy.getPixels(pixels, 0, width, 0, 0, width, height);
                return pixels;
            } finally {
                copy.recycle();
            }
        }
    }

    /** Everything on the screen, one thing on each line, by the names that 'uiautomator dump' has for all of it. */
    public String read() throws JSONException {
        forget();
        StringBuilder text = new StringBuilder();
        for (AccessibilityWindowInfo window : getWindows()) {
            // The bars of Android and the keyboard are always the same, unless somebody is busy with them.
            int kind = window.getType();
            boolean frame = kind != AccessibilityWindowInfo.TYPE_APPLICATION;
            if (!frame || window.isActive() || window.isFocused()) {
                read(window.getRoot(), 0, text);
            }
        }
        return text.toString();
    }

    /** Android remembers what was on the screen until it tells of changes, and this service does not want to hear of all. */
    private void forget() {
        if (Build.VERSION.SDK_INT >= 33) {
            clearCache();
        }
    }

    /** Brings something up to date that may be remembered. Says whether it is still there. */
    private static boolean isThere(AccessibilityNodeInfo node) {
        return node != null && (Build.VERSION.SDK_INT >= 33 || node.refresh());
    }

    @SuppressWarnings("deprecation")
    private static void read(AccessibilityNodeInfo node, int depth, StringBuilder text) throws JSONException {
        if (!isThere(node) || !node.isVisibleToUser()) {
            return;
        }
        Rect place = new Rect();
        node.getBoundsInScreen(place);
        JSONObject all = new JSONObject();
        all.put("depth", depth);
        all.put("class", node.getClassName());
        all.put("package", node.getPackageName());
        all.put("text", node.getText());
        all.put("content-desc", node.getContentDescription());
        all.put("resource-id", node.getViewIdResourceName());
        all.put("bounds", place.left + " " + place.top + " " + place.right + " " + place.bottom);
        all.put("clickable", node.isClickable());
        all.put("long-clickable", node.isLongClickable());
        all.put("scrollable", node.isScrollable());
        all.put("editable", node.isEditable());
        all.put("checkable", node.isCheckable());
        all.put("checked", node.isChecked());
        all.put("selected", node.isSelected());
        all.put("focused", node.isFocused());
        all.put("enabled", node.isEnabled());
        text.append(all).append('\n');
        for (int at = 0; at < node.getChildCount(); at++) {
            read(node.getChild(at), depth + 1, text);
        }
    }

    /** Moves a finger from one place to another, or only rests it there. Says whether Android did it. */
    public boolean touch(float x, float y, float toX, float toY, long time) throws Exception {
        Path way = new Path();
        way.moveTo(x, y);
        if (x != toX || y != toY) {
            way.lineTo(toX, toY);
        }
        GestureDescription gesture = new GestureDescription.Builder()
                .addStroke(new GestureDescription.StrokeDescription(way, 0, time))
                .build();
        CompletableFuture<Boolean> done = new CompletableFuture<>();
        boolean begun = dispatchGesture(gesture, new GestureResultCallback() {
            @Override
            public void onCompleted(GestureDescription gesture) {
                done.complete(true);
            }

            @Override
            public void onCancelled(GestureDescription gesture) {
                done.complete(false);
            }
        }, null);
        return begun && done.get(time + 5000, TimeUnit.MILLISECONDS);
    }

    /** Writes into the text field that has the cursor. Says whether there is one that takes it. */
    public boolean type(String text) {
        forget();
        AccessibilityNodeInfo field = findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
        if (!isThere(field)) {
            return false;
        }
        boolean enter = text.endsWith("\n") && !field.isMultiLine();
        String typed = enter ? text.substring(0, text.length() - 1) : text;
        boolean done = true;
        if (!typed.isEmpty()) {
            // Nobody gets to know what is in the field of a password, so it is replaced.
            boolean empty = field.getText() == null || field.isShowingHintText() || field.isPassword();
            StringBuilder all = new StringBuilder(empty ? "" : field.getText());
            int from = field.getTextSelectionStart(), to = field.getTextSelectionEnd();
            if (from < 0 || to < from || to > all.length()) {
                from = to = all.length();
            }
            all.replace(from, to, typed);
            Bundle with = new Bundle();
            with.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, all);
            done = field.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, with);
        }
        if (enter && done && Build.VERSION.SDK_INT >= 30) {
            done = field.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.getId());
        }
        return done;
    }
}
