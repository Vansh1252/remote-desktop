package com.remotedesk.phone;

import android.app.Activity;
import android.content.Intent;
import android.media.projection.MediaProjectionManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.view.View;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;

/** One screen, everything packed at the top: the phone this is for only shows its top ~30%. */
public class Main extends Activity {
    private static final int REQ_CAPTURE = 1;
    private TextView status;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        LinearLayout col = new LinearLayout(this);
        col.setOrientation(LinearLayout.VERTICAL);
        // Android 15+ draws apps under the status bar; push the content just below it.
        col.setOnApplyWindowInsetsListener((v, insets) -> {
            v.setPadding(32, insets.getSystemWindowInsetTop() + 16, 32, 0);
            return insets;
        });

        LinearLayout row = new LinearLayout(this);
        row.addView(button("1. Control", v -> startActivity(new Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))));
        row.addView(button("2. Start", v -> startActivityForResult(
                getSystemService(MediaProjectionManager.class).createScreenCaptureIntent(), REQ_CAPTURE)));
        row.addView(button("Stop", v -> stopService(new Intent(this, Share.class))));
        col.addView(row);

        status = new TextView(this);
        status.setTextSize(20);
        status.setTextIsSelectable(true);
        col.addView(status);
        setContentView(col);
    }

    private Button button(String label, View.OnClickListener onClick) {
        Button b = new Button(this);
        b.setText(label);
        b.setOnClickListener(onClick);
        return b;
    }

    // Control and Share come up asynchronously, so re-read their state every second while visible.
    private final Handler ui = new Handler(Looper.getMainLooper());
    private final Runnable tick = new Runnable() {
        @Override
        public void run() {
            refresh();
            ui.postDelayed(this, 1000);
        }
    };

    @Override
    protected void onResume() {
        super.onResume();
        tick.run();
    }

    @Override
    protected void onPause() {
        super.onPause();
        ui.removeCallbacks(tick);
    }

    @Override
    protected void onActivityResult(int req, int code, Intent data) {
        if (req == REQ_CAPTURE && code == RESULT_OK) {
            startForegroundService(new Intent(this, Share.class).putExtra("code", code).putExtra("data", data));
        }
    }

    private void refresh() {
        String url = Share.url;
        status.setText((url != null ? "Open on the laptop:\n" + url
                + "\nThe browser will warn you. Continue only if the certificate's SHA-256 starts with " + Share.certHash.substring(0, 16) : "Not sharing. Join a Wi-Fi network, then tap 2. Start")
                + "\n\nControl: " + (Control.me != null ? "ON" : "OFF, tap 1. Control and turn on Phone Share"));
    }
}
