# setup-windows.ps1 -Exe <app.exe> -Shots <folder>: goes through the first-run
# setup on Windows with the mouse, without an account, and checks what it saved. Every step
# leaves a screenshot.
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$Shots
)
$ErrorActionPreference = 'Stop'
$env:ICED_BACKEND = 'tiny-skia' # the test machines have no graphics card
# Setup only looks for a player on PATH; players-windows.ps1 plays in real ones.
$player = 'C:\setup-player\mpv.exe'
New-Item -ItemType Directory -Force (Split-Path $player) | Out-Null
Copy-Item "$env:SystemRoot\System32\where.exe" $player
$env:PATH = "$(Split-Path $player);$env:PATH"
New-Item -ItemType Directory -Force $Shots | Out-Null
Set-DisplayResolution -Width 1920 -Height 1080 -Force

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -Namespace Win32 -Name Ui -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
[DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr w, ref POINT p);
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr w);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string t);
[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
[DllImport("user32.dll")] public static extern void mouse_event(uint f, uint x, uint y, uint d, UIntPtr e);
'@

$app = Start-Process $Exe -PassThru
# By class and title: the process also has a hidden window, which MainWindowHandle may name.
$window = [IntPtr]::Zero
$deadline = (Get-Date).AddSeconds(60)
while ($window -eq [IntPtr]::Zero) {
    if ($app.HasExited) { throw "the app ended with $($app.ExitCode)" }
    if ((Get-Date) -gt $deadline) { throw 'no window after 60 s' }
    Start-Sleep -Milliseconds 500
    $window = [Win32.Ui]::FindWindow('Window Class', 'mimamori')
}
Start-Sleep -Seconds 4

function Save-Shot([string]$name) {
    $area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $image = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
    [System.Drawing.Graphics]::FromImage($image).CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $image.Save((Join-Path (Resolve-Path $Shots) "$name.png"))
}
# A click at a place in the window's content.
function Click([int]$x, [int]$y) {
    $p = [Win32.Ui+POINT]::new(); $p.X = $x; $p.Y = $y
    [void][Win32.Ui]::ClientToScreen($window, [ref]$p)
    [void][Win32.Ui]::SetForegroundWindow($window)
    [void][Win32.Ui]::SetCursorPos($p.X - 5, $p.Y)
    foreach ($i in 1..5) { [Win32.Ui]::mouse_event(1, 1, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 50 }
    [Win32.Ui]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 100
    [Win32.Ui]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Seconds 3
}
Save-Shot '1-login'
Click 496 638 # Continue without an account
Save-Shot '2-library'
Click 869 540 # Next
Save-Shot '3-player'
Click 869 560 # Start
Save-Shot '4-up-next'
if ($app.HasExited) { throw "the app ended with $($app.ExitCode)" }
$app.Kill()
$app.WaitForExit()

$db = Get-ChildItem $env:APPDATA, $env:LOCALAPPDATA -Recurse -Filter mimamori.db -ErrorAction SilentlyContinue |
    Select-Object -First 1
if (-not $db) { throw 'the app made no database' }
$saved = python -c @'
import json, sqlite3, sys
c = sqlite3.connect(sys.argv[1])
settings = {k: json.loads(v) for k, v in c.execute("SELECT key, value FROM settings")}
print(settings.get("player.kind"), settings.get("player.path"), *[r[0] for r in c.execute("SELECT path FROM library_roots")], sep="|")
'@ $db.FullName
Write-Output "saved: $saved"
$want = "mpv|$player|$([Environment]::GetFolderPath('MyVideos'))\Anime"
if ($saved -ne $want) { throw "setup saved '$saved', not '$want': see the screenshots" }
Write-Output 'setup-windows: ok'
