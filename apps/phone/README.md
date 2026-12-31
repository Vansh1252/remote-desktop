# Phone Share

Shows an Android phone's screen in a laptop browser over Wi-Fi and lets the laptop control it: click = tap, drag = swipe, wheel = scroll, keyboard = typing. Built for a phone whose screen is mostly broken, so the app's own buttons sit in the top strip of the screen.

## Install (pick one)

**With a USB cable (no taps on the phone needed).** USB debugging must be on.
```
powershell -ExecutionPolicy Bypass -File apps\phone\install.ps1
```
This installs the app, turns on its control permission, skips the "start recording?" prompt and opens it. Then tap **2. Start** on the phone.

**Without a cable.** Use Smart View to a TV so you can see the whole phone screen during setup.
1. Send `phone-share.apk` to the phone (Drive, WhatsApp to yourself, USB copy) and open it. Allow "install unknown apps".
2. In the app, tap **1. Control**. Turn on **Phone Share** under Installed apps and confirm.
   - On Android 13+, if the switch is greyed out, first go to Settings → Apps → Phone Share → ⋮ → **Allow restricted settings**.
3. Tap **2. Start**. Pick **Entire screen** and tap **Start now**.

The phone shows a link such as `https://192.168.1.5:8080/?k=12345678`. Open it on a laptop on the **same Wi-Fi**.

**The browser warns that the connection isn't private.** That's expected: the phone makes its own certificate, because no authority issues one for a home Wi-Fi address. Before you continue, open the certificate from the warning page and check that its SHA-256 fingerprint starts with the characters the phone shows. If it doesn't, something else on the network is answering: don't continue. The certificate stays the same until the app is uninstalled, so a new fingerprint later is a red flag too.

## How it works, and why

| Piece | What it does | Why this way |
|---|---|---|
| `Share.java` | Captures the screen (MediaProjection), encodes each new frame as a JPEG, and serves it as MJPEG on a tiny HTTPS server. | MJPEG plays in a plain `<img>` in every browser. That means no viewer app and no libraries on either side, and Wi-Fi has the bandwidth for it. Frames are only made when the screen changes, so an idle screen costs nothing. |
| HTTPS | The key, the picture and everything you type are encrypted. The certificate's private key is made in the Android keystore on the first start and can't be copied out. | Over plain HTTP anyone able to capture the Wi-Fi traffic could read all of it, passwords and the key included. |
| `Control.java` | Accessibility service that performs taps, swipes, Back/Home/Recents and text entry. | It's the only way an ordinary app may act on other apps without root or ADB. |
| `Main.java` | Buttons and status at the very top of the screen. | Only the top ~30% of the target phone works. |
| Key in the link | 8 random digits per session. Each wrong key costs 0.25 s, one at a time, so at most 4 guesses a second (~290 days on average to find it). | Without the link, others on the same Wi-Fi can't watch or control the phone. It doesn't shut down after N misses, because then a stale tab with an old link would kill a new session. |
| Screen wake lock | Keeps the screen on while sharing. | When the screen turns off the picture goes black and the phone locks. |

## Limits

- Needs a Wi-Fi (or other local) network: without one, sharing doesn't start.
- At most 32 connections, 8 per device, and 256 KB per request, which also caps how much text one paste can send.
- **Blocked screens show black.** Banking apps, and some WhatsApp screens such as QR codes, block screen capture. This is true for every screen-sharing app, Smart View included. Clicks still work there.
- A drag is sent as one swipe when the mouse is released, not as a live drag.
- Typing adds text at the end of the focused field.
- Rotating the phone letterboxes the picture.
- Only works on the same network. There's no internet relay.

## Build and check

```
powershell -ExecutionPolicy Bypass -File apps\phone\build.ps1   # needs Android SDK + JDK 17+, no Gradle
```

Verified on an Android 17 emulator, before the switch to HTTPS (not repeated since):
- The link without its key, or with a wrong key, returns 403.
- The page loads and the stream delivers JPEG frames at full phone resolution.
- Home, swipe-up-to-app-list, tapping a search box, typing (including spaces, backspace and an emoji), Esc = Back, opening Settings and wheel scroll all work from the browser, with no page errors.
