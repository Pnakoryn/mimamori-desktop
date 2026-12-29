# players-windows.ps1 [-Shots <folder>]: plays a clip in the real mpv and MPC-HC on Windows
# (crates/service/tests/player_real.rs). The players are pinned and checksummed. A screenshot
# shows each one a few seconds into the first session.
param([string]$Shots = 'shots')
$ErrorActionPreference = 'Stop'
$players = @(
    @{
        Kind = 'mpv'; Exe = 'mpv.exe'
        Url = 'https://github.com/mpv-player/mpv/releases/download/v0.42.0/mpv-v0.42.0-x86_64-pc-windows-msvc.zip'
        Sha256 = '8dd69cbab079086765fa5d873c09513b2834b85d146c1301718a757e8c0595ef'
    },
    @{
        Kind = 'mpc'; Exe = 'mpc-hc64.exe'
        Url = 'https://github.com/clsid2/mpc-hc/releases/download/2.8.6/MPC-HC.2.8.6.x64.zip'
        Sha256 = '8a1e8d6904e47f6b4bc4b4e11f6abe031cf930298c6818f43b829435cd880fec'
    }
)
New-Item -ItemType Directory -Force $Shots | Out-Null
$work = Join-Path ([System.IO.Path]::GetTempPath()) "mimamori-players-$PID"
New-Item -ItemType Directory $work | Out-Null

# Built first, so the screenshot's delay counts from the start of the player.
cargo test --locked -p mimamori-service --test player_real --no-run
if ($LASTEXITCODE -ne 0) { throw 'the test does not build' }

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$failed = @()
foreach ($p in $players) {
    $zip = Join-Path $work "$($p.Kind).zip"
    Invoke-WebRequest $p.Url -OutFile $zip
    if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne $p.Sha256) { throw "$($p.Kind): wrong checksum" }
    $dir = Join-Path $work $p.Kind
    Expand-Archive $zip $dir
    $exe = Get-ChildItem $dir -Recurse -Filter $p.Exe | Select-Object -First 1
    if (-not $exe) { throw "$($p.Exe) is not in the download" }
    # At its first start MPC-HC asks whether to look for updates, and plays nothing until then.
    if ($p.Kind -eq 'mpc') {
        Set-Content ([System.IO.Path]::ChangeExtension($exe.FullName, 'ini')) "[Settings]`r`nUpdaterAutoCheck=0"
    }

    $env:PLAYER = $p.Kind
    $env:PLAYER_PATH = $exe.FullName
    Write-Output "== $($p.Kind): $($exe.FullName)"
    $test = Start-Process cargo -PassThru -NoNewWindow -ArgumentList `
        'test --locked -q -p mimamori-service --test player_real -- --ignored --nocapture'
    $null = $test.Handle # keeps the exit code readable after the end
    Start-Sleep -Seconds 8
    $area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $image = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
    [System.Drawing.Graphics]::FromImage($image).CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $image.Save((Join-Path (Resolve-Path $Shots) "$($p.Kind).png"))
    # TEMP: what MPC answers
    if ($p.Kind -eq 'mpc') {
        $line = (Get-CimInstance Win32_Process -Filter "Name='mpc-hc64.exe'").CommandLine
        Write-Output "RAW $line"
        if ($line -match '/webport (\d+)') { curl.exe -s -i "http://127.0.0.1:$($Matches[1])/variables.html" | ForEach-Object { "RAW $_" } }
    }
    if (-not $test.WaitForExit(120000)) { $test.Kill($true); $failed += $p.Kind; continue }
    if ($test.ExitCode -ne 0) { $failed += $p.Kind }
}
if ($failed) { throw "failed: $($failed -join ', ')" }
Write-Output 'players-windows: ok'
