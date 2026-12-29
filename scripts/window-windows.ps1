# window-windows.ps1 -Exe <app.exe> -Shots <folder>: starts the app on Windows at several screen
# sizes and checks that its whole window is above the taskbar.
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$Shots
)
$ErrorActionPreference = 'Stop'
$env:ICED_BACKEND = 'tiny-skia' # the test machines have no graphics card
New-Item -ItemType Directory -Force $Shots | Out-Null
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -Namespace Win32 -Name Fit -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string t);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr w, out RECT r);
[DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr w);
[DllImport("user32.dll")] public static extern bool SystemParametersInfo(uint a, uint b, ref RECT r, uint c);
'@

$failed = @()
foreach ($size in @((1920, 1080), (1366, 768), (1024, 768))) {
    Set-DisplayResolution -Width $size[0] -Height $size[1] -Force
    Start-Sleep -Seconds 2
    $app = Start-Process $Exe -PassThru
    $window = [IntPtr]::Zero
    foreach ($i in 1..60) {
        $window = [Win32.Fit]::FindWindow('Window Class', 'mimamori')
        if ($window -ne [IntPtr]::Zero -or $app.HasExited) { break }
        Start-Sleep -Milliseconds 500
    }
    if ($window -eq [IntPtr]::Zero) { throw 'no app window' }
    Start-Sleep -Seconds 3
    $r = [Win32.Fit+RECT]::new(); [void][Win32.Fit]::GetWindowRect($window, [ref]$r)
    $free = [Win32.Fit+RECT]::new(); [void][Win32.Fit]::SystemParametersInfo(0x30, 0, [ref]$free, 0)
    $max = [Win32.Fit]::IsZoomed($window)
    # A window has an invisible frame around it, up to 8 px, also when it is maximised.
    $ok = $r.Left -ge $free.Left - 8 -and $r.Top -ge $free.Top - 8 -and
        $r.Right -le $free.Right + 8 -and $r.Bottom -le $free.Bottom + 8
    Write-Output "window on $($size -join 'x'): $($r.Left),$($r.Top) to $($r.Right),$($r.Bottom), free to $($free.Right),$($free.Bottom), maximised $max, fits $ok"
    $image = [System.Drawing.Bitmap]::new($size[0], $size[1])
    [System.Drawing.Graphics]::FromImage($image).CopyFromScreen(0, 0, 0, 0, $image.Size)
    $image.Save((Join-Path (Resolve-Path $Shots) "window-$($size -join 'x').png"))
    if (-not $ok -or ($size[0] -eq 1920 -and $max)) { $failed += $size -join 'x' }
    $app.Kill(); $app.WaitForExit()
}
if ($failed) { throw "the window does not fit: $($failed -join ', ')" }
Write-Output 'window-windows: ok'
