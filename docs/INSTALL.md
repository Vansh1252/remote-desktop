Pick the file for your computer. Every PC that should be controlled or control others needs the app; phones, tablets and any
other computer can use the web app in a browser instead.

| Your computer | File |
|---|---|
| Windows 10 or 11 | `windows.exe` |
| Mac, macOS 12.3 or newer (Apple Silicon and Intel) | `mac.dmg` |
| Ubuntu 24.04 or newer, Debian 13 or newer, Mint 22 | `linux.deb` |
| Fedora 40 or newer | `linux.rpm` |
| Another Linux | `linux.AppImage` |

**Windows:** open the file. Windows warns about an unknown publisher, because the app isn't signed yet: click **More info**,
then **Run anyway**.

**Mac:** open the file and drag RemoteDesk into Applications. The first time, macOS refuses to open it: go to System Settings →
Privacy & Security, scroll down and click **Open Anyway**. To share the Mac, turn RemoteDesk on there under **Screen & System
Audio Recording** and under **Accessibility**, then quit RemoteDesk and open it again.

**Linux:** install the `.deb` with `sudo apt install ./RemoteDesk-*-linux.deb`, or the `.rpm` with
`sudo dnf install ./RemoteDesk-*-linux.rpm`. Make the AppImage executable (`chmod +x`), then open it. The first time you share
the screen, GNOME asks: turn on **Allow Remote Interaction**, then click Share.
