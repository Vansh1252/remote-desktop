# Builds phone-share.apk with just the Android SDK + a JDK: no Gradle, no libraries to download.
# Run: powershell -ExecutionPolicy Bypass -File apps\phone\build.ps1
$ErrorActionPreference = 'Stop'
$sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { "$env:LOCALAPPDATA\Android\Sdk" }
$bt = Get-ChildItem "$sdk\build-tools" | Sort-Object { [version]$_.Name } | Select-Object -Last 1 -ExpandProperty FullName
$jar = Get-ChildItem "$sdk\platforms\*\android.jar" | Sort-Object FullName | Select-Object -Last 1 -ExpandProperty FullName
$here = $PSScriptRoot
$out = "$here\build"
function Invoke-Step { & $args[0] $args[1..($args.Count - 1)]; if ($LASTEXITCODE) { throw "failed: $($args[0])" } }

Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force "$out\gen", "$out\classes", "$out\dex" | Out-Null

Invoke-Step "$bt\aapt2.exe" compile --dir "$here\res" -o "$out\res.zip"
Invoke-Step "$bt\aapt2.exe" link -I $jar --manifest "$here\AndroidManifest.xml" --java "$out\gen" `
    --min-sdk-version 29 --target-sdk-version 36 --version-code 1 --version-name 1.0 -o "$out\unsigned.apk" "$out\res.zip"

$src = @(Get-ChildItem -Recurse "$here\src", "$out\gen" -Filter *.java | ForEach-Object FullName)
Invoke-Step javac --release 17 -classpath $jar -d "$out\classes" @src
$classes = @(Get-ChildItem -Recurse "$out\classes" -Filter *.class | ForEach-Object FullName)
Invoke-Step "$bt\d8.bat" --release --min-api 29 --lib $jar --output "$out\dex" @classes

Push-Location "$out\dex"
try { Invoke-Step "$bt\aapt.exe" add "$out\unsigned.apk" classes.dex | Out-Null } finally { Pop-Location }
Invoke-Step "$bt\zipalign.exe" -f -p 4 "$out\unsigned.apk" "$out\aligned.apk"

# Signed with the standard Android debug key (created once in ~/.android, never in the repo).
$ks = "$env:USERPROFILE\.android\debug.keystore"
if (-not (Test-Path $ks)) {
    New-Item -ItemType Directory -Force (Split-Path $ks) | Out-Null
    Invoke-Step keytool -genkeypair -keystore $ks -storepass android -keypass android -alias androiddebugkey `
        -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Android Debug,O=Android,C=US"
}
Invoke-Step "$bt\apksigner.bat" sign --ks $ks --ks-pass pass:android --out "$here\phone-share.apk" "$out\aligned.apk"
Write-Host "Built $here\phone-share.apk"
