package com.forresttechnologies.emupilot.blood;

import android.app.Activity;
import android.graphics.Color;
import android.graphics.Typeface;
import android.os.Bundle;
import android.widget.ScrollView;
import android.widget.TextView;
import java.io.BufferedReader;
import java.io.File;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;

/**
 * Experimental Blood Android launcher activity.
 * Runs the bundled aarch64-linux-android Blood binaries from nativeLibraryDir
 * and displays live diagnostics in a standalone side-by-side package
 * (com.forresttechnologies.emupilot.blood).
 */
public final class Main extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        ScrollView scroll = new ScrollView(this);
        scroll.setBackgroundColor(Color.parseColor("#10141A"));

        TextView view = new TextView(this);
        view.setTypeface(Typeface.MONOSPACE);
        view.setTextColor(Color.parseColor("#E5EFFC"));
        view.setTextSize(13f);
        view.setPadding(36, 64, 36, 64);
        view.setText("EmuPilot Blood (Experimental)\nStarting native Blood runtime...");
        scroll.addView(view);
        setContentView(scroll);

        final String libDir = getApplicationInfo().nativeLibraryDir;
        new Thread(() -> {
            StringBuilder out = new StringBuilder();
            out.append("EmuPilot Blood (Experimental Android)\n");
            out.append("Package: ").append(getPackageName()).append("\n");
            out.append("Native dir: ").append(libDir).append("\n\n");
            runBinary(out, libDir, "libemupilot_android_blood.so", "--app");
            runBinary(out, libDir, "libemupilot_android_blood.so", "--ui");
            runBinary(out, libDir, "libemupilot_space_blood.so", "--space");
            runBinary(out, libDir, "libemupilot_tools_blood.so");
            final String text = out.toString();
            runOnUiThread(() -> view.setText(text));
        }).start();
    }

    private static void runBinary(StringBuilder out, String libDir, String name, String... args) {
        File exe = new File(libDir, name);
        out.append("$ ").append(name);
        for (String a : args) {
            out.append(' ').append(a);
        }
        out.append('\n');
        if (!exe.exists()) {
            out.append("  [missing: ").append(exe.getAbsolutePath()).append("]\n\n");
            return;
        }
        try {
            String[] cmd = new String[1 + args.length];
            cmd[0] = exe.getAbsolutePath();
            System.arraycopy(args, 0, cmd, 1, args.length);
            Process proc = new ProcessBuilder(cmd).redirectErrorStream(true).start();
            try (BufferedReader reader = new BufferedReader(
                    new InputStreamReader(proc.getInputStream(), StandardCharsets.UTF_8))) {
                String line;
                while ((line = reader.readLine()) != null) {
                    out.append("  ").append(line).append('\n');
                }
            }
            int code = proc.waitFor();
            out.append("  exit=").append(code).append("\n\n");
        } catch (Exception e) {
            out.append("  error: ").append(e.getMessage()).append("\n\n");
        }
    }
}
