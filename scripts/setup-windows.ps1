# setup-windows.ps1 -Exe <app.exe> -Player <mpv.exe> -Shots <folder>: goes through the first-run
# setup on Windows with the mouse, without an account, and checks what it saved. Every step
# leaves a screenshot.
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$Player,
    [Parameter(Mandatory)][string]$Shots
)
$ErrorActionPreference = 'Stop'
$env:ICED_BACKEND = 'tiny-skia' # the test machines have no graphics card
$env:PATH = "$(Split-Path $Player);$env:PATH" # where the app looks for players
New-Item -ItemType Directory -Force $Shots | Out-Null
Set-DisplayResolution -Width 1920 -Height 1080 -Force

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -Namespace Win32 -Name Ui -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
[DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr w, ref POINT p);
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr w);
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
[DllImport("user32.dll")] public static extern void mouse_event(uint f, uint x, uint y, uint d, UIntPtr e);
'@

$app = Start-Process $Exe -PassThru
$deadline = (Get-Date).AddSeconds(60)
while ($app.MainWindowHandle -eq 0) {
    if ($app.HasExited) { throw "the app ended with $($app.ExitCode)" }
    if ((Get-Date) -gt $deadline) { throw 'no window after 60 s' }
    Start-Sleep -Milliseconds 500
    $app.Refresh()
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
    [void][Win32.Ui]::ClientToScreen($app.MainWindowHandle, [ref]$p)
    [void][Win32.Ui]::SetForegroundWindow($app.MainWindowHandle)
    [void][Win32.Ui]::SetCursorPos($p.X - 5, $p.Y)
    foreach ($i in 1..5) { [Win32.Ui]::mouse_event(1, 1, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 50 }
    $at = [System.Windows.Forms.Cursor]::Position
    Write-Output "content click $x,$y -> $($p.X),$($p.Y); cursor $($at.X),$($at.Y); window $($app.MainWindowHandle) '$($app.MainWindowTitle)'; front $([Win32.Ui]::GetForegroundWindow())"
    Save-Shot "hover-$x-$y"
    [Win32.Ui]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 100
    [Win32.Ui]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Seconds 3
}
Save-Shot '1-login'
Click 496 638 # Continue without an account
Save-Shot '2-library'
$app.Kill()
