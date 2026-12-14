# Installs Phone Share over USB and grants both permissions, so no dialog on the phone needs a tap.
# Needs USB debugging on and the phone plugged in. Run: powershell -ExecutionPolicy Bypass -File apps\phone\install.ps1
$ErrorActionPreference = 'Stop'
$adb = (Get-Command adb -ErrorAction SilentlyContinue).Source
if (-not $adb) { $adb = Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet\Packages\Genymobile.scrcpy*", "$env:LOCALAPPDATA\Android\Sdk\platform-tools" -Recurse -Filter adb.exe -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty FullName }
$pkg = 'com.remotedesk.phone'

Write-Host "Waiting for the phone (tap Allow on it if asked)..."
& $adb wait-for-device
& $adb install -r "$PSScriptRoot\phone-share.apk"
# Keep any accessibility services already on, add ours.
$on = (& $adb shell settings get secure enabled_accessibility_services).Trim()
$svc = "$pkg/.Control"
if ($on -notmatch [regex]::Escape($svc)) {
    $list = if ($on -and $on -ne 'null') { "${on}:$svc" } else { $svc }
    & $adb shell settings put secure enabled_accessibility_services "'$list'"
}
& $adb shell settings put secure accessibility_enabled 1
& $adb shell appops set $pkg PROJECT_MEDIA allow    # skips the "start recording?" dialog
& $adb shell am start -n "$pkg/.Main" | Out-Null
Write-Host "`nInstalled. On the phone tap '2. Start' (top of the screen), then open the link it shows on this laptop."
