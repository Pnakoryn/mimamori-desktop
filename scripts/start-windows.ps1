# start-windows.ps1 -Exe <app.exe> -Shots <folder>: starts the release build on a Windows machine
# where it never ran, keeps a screenshot, and checks that a second start leaves one app running.
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$Shots
)
$ErrorActionPreference = 'Stop'
# The test machines have no graphics card.
$env:ICED_BACKEND = 'tiny-skia'
New-Item -ItemType Directory -Force $Shots | Out-Null

Add-Type -Namespace Win32 -Name Window -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern int GetClassName(IntPtr window, System.Text.StringBuilder name, int size);
'@

$app = Start-Process $Exe -PassThru
try {
    $deadline = (Get-Date).AddSeconds(60)
    while ($app.MainWindowHandle -eq 0) {
        if ($app.HasExited) { throw "the app ended with $($app.ExitCode)" }
        if ((Get-Date) -gt $deadline) { throw 'no window after 60 s' }
        Start-Sleep -Milliseconds 500
        $app.Refresh()
    }
    Start-Sleep -Seconds 5

    Add-Type -AssemblyName System.Windows.Forms, System.Drawing
    $area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $image = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
    $canvas = [System.Drawing.Graphics]::FromImage($image)
    $canvas.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $image.Save((Join-Path (Resolve-Path $Shots) 'start.png'))

    # A failed start shows an error box, also titled "mimamori". Windows gives every dialog the
    # class #32770. Asked after the screenshot, which then shows the error.
    $app.Refresh()
    if ($app.HasExited) { throw "the app ended with $($app.ExitCode)" }
    $class = [System.Text.StringBuilder]::new(256)
    [void][Win32.Window]::GetClassName($app.MainWindowHandle, $class, $class.Capacity)
    if ($class.Length -eq 0 -or $class.ToString() -eq '#32770') {
        throw "no app window but '$class': see the screenshot"
    }

    if (-not (Get-ChildItem $env:APPDATA, $env:LOCALAPPDATA -Recurse -Filter '*.db' -ErrorAction SilentlyContinue |
            Where-Object FullName -Like '*mimamori*')) {
        throw 'the app made no database'
    }

    $second = Start-Process $Exe -PassThru
    if (-not $second.WaitForExit(20000)) { $second.Kill(); throw 'a second start kept running' }
    if ($second.ExitCode -ne 0) { throw "a second start ended with $($second.ExitCode)" }
    $app.Refresh()
    if ($app.HasExited) { throw 'the first app ended after a second start' }
    Write-Output 'start-windows: ok'
}
finally {
    if (-not $app.HasExited) { $app.Kill() }
}
