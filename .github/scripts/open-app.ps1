# Opens the release build and checks that its window appears and stays open.
$ErrorActionPreference = 'Stop'
$env:APPDATA = Join-Path $env:RUNNER_TEMP 'appdata'
$app = Start-Process target/release/android-launcher.exe -PassThru
$title = ''
foreach ($i in 1..30) {
    Start-Sleep -Seconds 1
    $app.Refresh()
    if ($app.HasExited) { throw "The app closed with exit code $($app.ExitCode)" }
    $title = $app.MainWindowTitle
    if ($title -and $i -ge 10) { break }
}
if ($title -ne 'Android Launcher') { throw "No window appeared (title: '$title')" }
$size = (Get-Item target/release/android-launcher.exe).Length / 1MB
$memory = $app.PrivateMemorySize64 / 1MB
Write-Output ('::notice title=App size::{0:N1} MB on disk, {1:N0} MB of memory while open' -f $size, $memory)
Stop-Process -Id $app.Id
