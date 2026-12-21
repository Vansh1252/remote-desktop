package com.remotedesk.phone;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.graphics.Bitmap;
import android.graphics.PixelFormat;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.Image;
import android.media.ImageReader;
import android.media.projection.MediaProjection;
import android.media.projection.MediaProjectionManager;
import android.net.Uri;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.PowerManager;
import android.util.DisplayMetrics;
import android.view.WindowManager;

import java.io.BufferedOutputStream;
import java.io.BufferedReader;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.BindException;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.net.ServerSocket;
import java.net.Socket;
import java.security.SecureRandom;
import java.util.Collections;

import static java.nio.charset.StandardCharsets.UTF_8;

/**
 * Captures the screen and serves it to a browser on the same Wi-Fi:
 *   GET /?k=KEY   the control page
 *   GET /s?k=KEY  the screen as MJPEG (an endless multipart JPEG response every browser shows in an img)
 *   GET /i?k=KEY&a=...  one input command, handed to Control
 * MJPEG over plain HTTP needs no libraries on either side; Wi-Fi has the bandwidth for it.
 */
public class Share extends Service {
    private static final int PORT = 8080;
    private static final int MAX_SIDE = 720;      // shorter side of the picture sent; enough to read text
    private static final int JPEG_QUALITY = 60;
    // Each wrong key costs this long, one at a time across all connections: at most 4 guesses/s,
    // so 8 digits take ~290 days on average. (Stopping after N misses let a stale tab kill a new session.)
    private static final int WRONG_KEY_DELAY_MS = 250;
    private static final Object wrongKeyGate = new Object();

    static volatile String url;
    static volatile int realW, realH;             // real screen size in pixels, for Control's gestures

    private final String key = String.format("%08d", new SecureRandom().nextInt(100_000_000));
    private final Object frameLock = new Object();
    private byte[] frame;                         // latest JPEG; guarded by frameLock
    private long frameSeq;                        // bumped on each new frame; guarded by frameLock
    private volatile boolean stopped;

    private MediaProjection projection;
    private VirtualDisplay display;
    private ImageReader reader;
    private HandlerThread captureThread;
    private ServerSocket server;
    private PowerManager.WakeLock wake;
    private Bitmap scratch;                       // reused every frame, only touched on captureThread

    @Override
    public IBinder onBind(Intent i) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        if (projection != null || intent == null) return START_NOT_STICKY;

        // Android 14+ requires the media-projection foreground service to be running before getMediaProjection.
        NotificationManager nm = getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel("share", "Sharing", NotificationManager.IMPORTANCE_LOW));
        Notification n = new Notification.Builder(this, "share")
                .setContentTitle("Phone Share: screen is being shared")
                .setSmallIcon(android.R.drawable.ic_menu_view).build();
        startForeground(1, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION);

        projection = getSystemService(MediaProjectionManager.class)
                .getMediaProjection(intent.getIntExtra("code", 0), intent.<Intent>getParcelableExtra("data")); // typed overload is API 33+
        if (projection == null) {
            stopSelf();
            return START_NOT_STICKY;
        }

        captureThread = new HandlerThread("capture");
        captureThread.start();
        Handler h = new Handler(captureThread.getLooper());
        projection.registerCallback(new MediaProjection.Callback() {
            @Override
            public void onStop() {
                stopSelf(); // user tapped "stop sharing" in the system UI
            }
        }, h);

        DisplayMetrics m = new DisplayMetrics();
        getSystemService(WindowManager.class).getDefaultDisplay().getRealMetrics(m);
        realW = m.widthPixels;
        realH = m.heightPixels;
        // ponytail: size fixed at start; rotating the phone letterboxes the picture. Recreate the display on rotation if needed.
        float scale = Math.min(1f, (float) MAX_SIDE / Math.min(realW, realH));
        int w = Math.round(realW * scale) & ~1, hgt = Math.round(realH * scale) & ~1;
        reader = ImageReader.newInstance(w, hgt, PixelFormat.RGBA_8888, 2);
        reader.setOnImageAvailableListener(r -> grab(r, w, hgt), h);
        display = projection.createVirtualDisplay("phone-share", w, hgt, m.densityDpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, reader.getSurface(), null, h);

        // Keep the screen on: when it turns off the picture goes black and the phone locks.
        wake = getSystemService(PowerManager.class).newWakeLock(
                PowerManager.SCREEN_DIM_WAKE_LOCK | PowerManager.ACQUIRE_CAUSES_WAKEUP, "phoneshare:screen");
        wake.acquire();

        String ip = wifiIp();
        try {
            server = bind(ip);
        } catch (IOException e) {
            stopSelf();
            return START_NOT_STICKY;
        }
        url = "http://" + (ip != null ? ip : "PHONE-IP") + ":" + server.getLocalPort() + "/?k=" + key;
        new Thread(this::acceptLoop, "http").start();
        return START_NOT_STICKY;
    }

    // Only on the Wi-Fi address: listening on every interface would also take connections over mobile
    // data, where a public IPv6 address can make the page reachable from the internet.
    private static ServerSocket bind(String ip) throws IOException {
        InetAddress at = ip != null ? InetAddress.getByName(ip) : null; // null: no LAN address found, all interfaces
        try {
            return new ServerSocket(PORT, 0, at);
        } catch (BindException busy) {
            return new ServerSocket(0, 0, at); // any free port; the URL on screen shows which
        }
    }

    // Runs on captureThread. Encodes every new frame; the screen only produces frames when it changes,
    // so an idle screen costs nothing, and the last frame is never dropped (no throttle to lose it).
    private void grab(ImageReader r, int w, int h) {
        Image img = r.acquireLatestImage();
        if (img == null) return;
        try {
            Image.Plane p = img.getPlanes()[0];
            int stride = p.getRowStride() / p.getPixelStride(); // rows may be padded past w
            if (scratch == null || scratch.getWidth() != stride) {
                scratch = Bitmap.createBitmap(stride, h, Bitmap.Config.ARGB_8888);
            }
            scratch.copyPixelsFromBuffer(p.getBuffer());
            Bitmap pic = stride == w ? scratch : Bitmap.createBitmap(scratch, 0, 0, w, h);
            ByteArrayOutputStream out = new ByteArrayOutputStream(64 * 1024);
            pic.compress(Bitmap.CompressFormat.JPEG, JPEG_QUALITY, out);
            synchronized (frameLock) {
                frame = out.toByteArray();
                frameSeq++;
                frameLock.notifyAll();
            }
        } finally {
            img.close();
        }
    }

    private void acceptLoop() {
        try {
            while (!stopped) {
                Socket c = server.accept();
                new Thread(() -> handle(c), "http-conn").start();
            }
        } catch (IOException closed) {
            // server socket closed by onDestroy
        }
    }

    private void handle(Socket c) {
        try (Socket s = c) {
            s.setSoTimeout(10_000); // a client that never finishes its request doesn't hold a thread forever
            BufferedReader in = new BufferedReader(new InputStreamReader(s.getInputStream(), UTF_8));
            String requestLine = in.readLine();
            for (String l = in.readLine(); l != null && !l.isEmpty(); l = in.readLine()) { /* skip headers */ }
            String[] parts = requestLine == null ? new String[0] : requestLine.split(" ");
            OutputStream out = new BufferedOutputStream(s.getOutputStream());
            if (parts.length < 2) return;

            Uri u = Uri.parse(parts[1]);
            if (!key.equals(u.getQueryParameter("k"))) {
                synchronized (wrongKeyGate) {
                    Thread.sleep(WRONG_KEY_DELAY_MS);
                }
                reply(out, "403 Forbidden", "text/plain", "Wrong or missing key. Copy the full link from the phone.".getBytes(UTF_8));
                return;
            }
            String path = String.valueOf(u.getPath());
            switch (path) {
                case "/": reply(out, "200 OK", "text/html; charset=utf-8", PAGE.getBytes(UTF_8)); break;
                case "/s": stream(out); break;
                case "/i": Control.run(u); reply(out, "204 No Content", "text/plain", new byte[0]); break;
                default: reply(out, "404 Not Found", "text/plain", new byte[0]); break;
            }
        } catch (IOException | InterruptedException gone) {
            // browser closed the tab or the Wi-Fi dropped; nothing to clean up beyond the socket
        }
    }

    private void stream(OutputStream out) throws IOException, InterruptedException {
        out.write(("HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=frame\r\n"
                + "Cache-Control: no-store\r\nConnection: close\r\n\r\n").getBytes(UTF_8));
        long seen = -1;
        while (true) {
            byte[] f;
            synchronized (frameLock) {
                while (!stopped && (frame == null || frameSeq == seen)) frameLock.wait();
                if (stopped) return;
                f = frame;
                seen = frameSeq;
            }
            out.write(("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: " + f.length + "\r\n\r\n").getBytes(UTF_8));
            out.write(f);
            out.write("\r\n".getBytes(UTF_8));
            out.flush();
        }
    }

    private static void reply(OutputStream out, String status, String type, byte[] body) throws IOException {
        out.write(("HTTP/1.1 " + status + "\r\nContent-Type: " + type + "\r\nContent-Length: " + body.length
                + "\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n").getBytes(UTF_8));
        out.write(body);
        out.flush();
    }

    // Prefer the Wi-Fi interface: mobile data can also have a private 10.x address the laptop can't reach.
    // Null if there is no private IPv4 address at all.
    private static String wifiIp() {
        String any = null;
        try {
            for (NetworkInterface n : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                for (InetAddress a : Collections.list(n.getInetAddresses())) {
                    if (!(a instanceof Inet4Address) || !a.isSiteLocalAddress()) continue;
                    if (n.getName().startsWith("wlan")) return a.getHostAddress();
                    if (any == null) any = a.getHostAddress();
                }
            }
        } catch (IOException ignored) {
            // no interfaces readable; fall through
        }
        return any;
    }

    @Override
    public void onDestroy() {
        stopped = true;
        url = null;
        synchronized (frameLock) {
            frameLock.notifyAll(); // wake streams so they exit
        }
        try {
            if (server != null) server.close();
        } catch (IOException ignored) {
            // already closed
        }
        if (display != null) display.release();
        if (reader != null) reader.close();
        if (projection != null) projection.stop();
        if (captureThread != null) captureThread.quitSafely();
        if (wake != null && wake.isHeld()) wake.release();
        super.onDestroy();
    }

    private static final String PAGE = """
            <!doctype html><meta name=viewport content="width=device-width"><title>Phone Share</title>
            <style>
            body{margin:0;background:#111;color:#bbb;font:14px system-ui;display:flex;flex-direction:column;align-items:center;height:100vh}
            #bar{padding:6px;display:flex;gap:6px;align-items:center;flex-wrap:wrap;justify-content:center}
            button{padding:6px 14px;font:inherit}
            img{max-width:100%;max-height:calc(100vh - 56px);touch-action:none;user-select:none;cursor:pointer;background:#000}
            </style>
            <div id=bar>
              <button data-a=back>Back</button><button data-a=home>Home</button>
              <button data-a=recents>Apps</button><button data-a=notifs>Notifications</button>
              <span>click = tap &middot; hold = long-press &middot; drag = swipe &middot; wheel = scroll &middot; type / paste = text &middot; Esc = back</span>
            </div>
            <img id=screen draggable=false alt="Waiting for the phone screen...">
            <script>
            const k = new URLSearchParams(location.search).get('k');
            const img = document.getElementById('screen');
            const load = () => { img.src = '/s?k=' + k + '&t=' + Date.now(); };
            img.onerror = () => setTimeout(load, 2000);
            load();

            // One request at a time, so typed letters arrive in order.
            let queue = Promise.resolve();
            const send = p => {
              const qs = Object.entries(p).map(([a, b]) => a + '=' + encodeURIComponent(b)).join('&');
              queue = queue.then(() => fetch('/i?k=' + k + '&' + qs)).catch(() => {});
            };

            const pos = e => { const r = img.getBoundingClientRect(); return [(e.clientX - r.left) / r.width, (e.clientY - r.top) / r.height]; };
            let down = null;
            img.onpointerdown = e => { img.setPointerCapture(e.pointerId); down = [...pos(e), performance.now()]; };
            img.onpointerup = e => {
              if (!down) return;
              const [x, y] = pos(e), [x0, y0, t] = down, held = performance.now() - t;
              down = null;
              const moved = Math.hypot(x - x0, y - y0) > 0.01;
              if (moved) send({a: 'g', x1: x0, y1: y0, x2: x, y2: y, ms: Math.round(Math.min(Math.max(held, 100), 3000))});
              else send({a: 'g', x1: x0, y1: y0, x2: x0, y2: y0, ms: held > 500 ? 700 : 50});
            };
            let lastWheel = 0;
            img.onwheel = e => {
              e.preventDefault();
              if (performance.now() - lastWheel < 300) return;
              lastWheel = performance.now();
              const [x, y] = pos(e), y2 = Math.min(0.95, Math.max(0.05, y - Math.sign(e.deltaY) * 0.3));
              send({a: 'g', x1: x, y1: y, x2: x, y2, ms: 250});
            };

            document.onkeydown = e => {
              if (e.ctrlKey || e.metaKey || e.altKey) return;
              const a = {Backspace: 'bksp', Enter: 'enter', Escape: 'back'}[e.key];
              if (a) send({a});
              else if (e.key.length === 1) send({a: 'text', s: e.key});
              else return;
              e.preventDefault();
            };
            document.onpaste = e => send({a: 'text', s: e.clipboardData.getData('text')});
            for (const b of document.querySelectorAll('[data-a]')) {
              b.onmousedown = e => e.preventDefault(); // keep focus off buttons so Enter/Space go to the phone
              b.onclick = () => send({a: b.dataset.a});
            }
            </script>
            """;
}
