package com.forresttechnologies.emupilot;

import android.content.Context;
import android.text.Editable;
import android.text.InputType;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;

/**
 * Takes what a keyboard on the screen writes. A window without such a view only hears of keys, and so of no accents, no
 * emoji and none of the letters that are put together from several keys.
 */
@SuppressWarnings("restricted") // What newer versions of Java say about loading a library.
final class Letters extends View {
    static {
        // Android opened this library already, but does not look for the methods below in it unless it is asked to.
        System.loadLibrary("emupilot_android");
    }

    Letters(Context context) {
        super(context);
        setFocusable(true);
        setFocusableInTouchMode(true);
    }

    static native void typed(String text);

    /** Something else happened that the app should look at. */
    static native void look();

    static native void back();

    void keyboard(boolean show) {
        InputMethodManager keyboards = getContext().getSystemService(InputMethodManager.class);
        if (show) {
            requestFocus();
            keyboards.showSoftInput(this, 0);
        } else {
            keyboards.hideSoftInputFromWindow(getWindowToken(), 0);
        }
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return true;
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo info) {
        // As for a password that is shown, keyboards hand over every letter at once and correct nothing.
        info.inputType = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
                | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
        info.imeOptions = EditorInfo.IME_ACTION_NONE | EditorInfo.IME_FLAG_NO_FULLSCREEN
                | EditorInfo.IME_FLAG_NO_EXTRACT_UI;
        return new BaseInputConnection(this, true) {
            private boolean handOver() {
                Editable text = getEditable();
                if (text.length() > 0) {
                    typed(text.toString());
                    text.clear();
                }
                return true;
            }

            @Override
            public boolean commitText(CharSequence text, int cursor) {
                super.commitText(text, cursor);
                return handOver();
            }

            @Override
            public boolean finishComposingText() {
                super.finishComposingText();
                return handOver();
            }

            @Override
            public boolean deleteSurroundingText(int before, int after) {
                // What is before the cursor is in the program by now, which only knows the key.
                for (int i = 0; i < before; i++) {
                    sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DEL));
                    sendKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_DEL));
                }
                return super.deleteSurroundingText(before, after);
            }
        };
    }
}
