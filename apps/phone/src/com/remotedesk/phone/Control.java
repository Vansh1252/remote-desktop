package com.remotedesk.phone;

import android.accessibilityservice.AccessibilityService;
import android.accessibilityservice.GestureDescription;
import android.content.Intent;
import android.graphics.Path;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;

/**
 * Turns laptop input into taps, swipes, keys and text. Android only lets an accessibility
 * service inject gestures into other apps without root or ADB, so that is what this is.
 */
public class Control extends AccessibilityService {
    static volatile Control me;

    @Override
    protected void onServiceConnected() {
        me = this;
    }

    @Override
    public boolean onUnbind(Intent intent) {
        me = null;
        return super.onUnbind(intent);
    }

    @Override
    public void onAccessibilityEvent(AccessibilityEvent e) {}

    @Override
    public void onInterrupt() {}

    /** One input command from the page: /i?a=g|back|home|recents|notifs|text|bksp|enter&... */
    static void run(Uri u) {
        Control c = me;
        if (c == null) return;
        String a = String.valueOf(u.getQueryParameter("a"));
        switch (a) {
            case "back": c.performGlobalAction(GLOBAL_ACTION_BACK); break;
            case "home": c.performGlobalAction(GLOBAL_ACTION_HOME); break;
            case "recents": c.performGlobalAction(GLOBAL_ACTION_RECENTS); break;
            case "notifs": c.performGlobalAction(GLOBAL_ACTION_NOTIFICATIONS); break;
            case "g": c.gesture(frac(u, "x1"), frac(u, "y1"), frac(u, "x2"), frac(u, "y2"),
                    (long) Math.max(1, Math.min(5000, num(u, "ms", 50)))); break;
            case "text": c.edit(u.getQueryParameter("s"), false); break;
            case "bksp": c.edit(null, true); break;
            case "enter": c.enter(); break;
            default: break; // unknown commands are ignored
        }
    }

    private static float num(Uri u, String name, float fallback) {
        try {
            return Float.parseFloat(u.getQueryParameter(name));
        } catch (NullPointerException | NumberFormatException e) {
            return fallback;
        }
    }

    // Page sends positions as 0..1 of the picture, so the page never needs the phone's resolution.
    private static float frac(Uri u, String name) {
        return Math.max(0f, Math.min(1f, num(u, name, 0.5f)));
    }

    // Same start and end point = tap (or long-press if ms is long); otherwise a swipe.
    // ponytail: one stroke sent on mouse-up, not a live drag; continueStroke() if live dragging is needed.
    private void gesture(float x1, float y1, float x2, float y2, long ms) {
        int w = Share.realW, h = Share.realH;
        if (w == 0) return;
        Path p = new Path();
        p.moveTo(x1 * (w - 1), y1 * (h - 1));
        p.lineTo(x2 * (w - 1), y2 * (h - 1));
        dispatchGesture(new GestureDescription.Builder()
                .addStroke(new GestureDescription.StrokeDescription(p, 0, ms)).build(), null, null);
    }

    private AccessibilityNodeInfo focusedField() {
        AccessibilityNodeInfo n = findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
        return n != null && n.isEditable() ? n : null;
    }

    // ponytail: edits at the end of the field, ignoring the cursor; good enough for chats, search and PINs.
    private void edit(String add, boolean backspace) {
        AccessibilityNodeInfo n = focusedField();
        if (n == null) return;
        CharSequence t = n.getText();
        String cur = t == null || n.isShowingHintText() ? "" : t.toString();
        String next = backspace
                ? (cur.isEmpty() ? cur : cur.substring(0, cur.offsetByCodePoints(cur.length(), -1)))
                : cur + (add == null ? "" : add);
        Bundle args = new Bundle();
        args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, next);
        n.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args);
    }

    private void enter() {
        AccessibilityNodeInfo n = focusedField();
        if (n != null && Build.VERSION.SDK_INT >= 30) {
            n.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.getId());
        }
    }
}
