# Prueba el paso de %LOCALAPPDATA%\MusicRG a %LOCALAPPDATA%\RG Tools: instala
# la 4.1.4 publicada, la actualiza con el instalador nuevo y mira que todo
# quede en su sitio. Instala y borra de verdad: solo en GitHub Actions.
param([Parameter(Mandatory)][string]$Installer)
$ErrorActionPreference = "Stop"
if (-not $env:GITHUB_ACTIONS) { throw "Solo en GitHub Actions: tocaria la app instalada en este PC." }

# Los fallos se juntan y salen como avisos en el resumen de la ejecucion.
$script:fails = 0
function Note($text) { Write-Host ("::error::" + ($text -replace "`r?`n", "%0A")) }
trap { Note "Error en la linea $($_.InvocationInfo.ScriptLineNumber): $_"; exit 1 }
function State {
    $files = Get-ChildItem $old, $new, "$env:APPDATA\MusicRG", "$env:APPDATA\RG Tools" -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object FullName
    $links = $menu, $desk | ForEach-Object { if (Test-Path $_) { "$_ -> $(Target $_)" } else { "$_ (no existe)" } }
    $reg = (Get-ItemProperty $run -ErrorAction SilentlyContinue).MusicRG
    (@($files) + $links + "Run: $reg") -join "`n"
}
function Assert($ok, $what) {
    if ($ok) { Write-Host "ok  $what"; return }
    $script:fails++
    Note "FALLO: $what`n$(State)"
}
function Target($lnk) { (New-Object -ComObject WScript.Shell).CreateShortcut($lnk).TargetPath }
function Setup($exe, $argList) {
    $p = Start-Process $exe -ArgumentList $argList -PassThru
    if (-not $p.WaitForExit(120000)) { throw "$exe no termina" }
    Assert ($p.ExitCode -eq 0) "$([IO.Path]::GetFileName($exe)) $argList"
}

$old = "$env:LOCALAPPDATA\MusicRG"; $new = "$env:LOCALAPPDATA\RG Tools"
$run = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$menu = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\RG Tools.lnk"
$desk = Join-Path ([Environment]::GetFolderPath("Desktop")) "RG Tools.lnk"

$prev = "$env:RUNNER_TEMP\prev-setup.exe"
Invoke-WebRequest "https://github.com/x-Raul/RGTools/releases/download/v4.1.4/MusicRG_4.1.4_x64-setup.exe" -OutFile $prev
Setup $prev "/S"
Assert (Test-Path "$old\musicrg.exe") "la 4.1.4 esta en MusicRG"
Assert ((Target $menu) -eq "$old\musicrg.exe") "su acceso directo apunta a MusicRG"

# Datos, ajustes, arranque con Windows y la DLL cargada, como en un PC de verdad.
Set-Content "$old\search.idx" "indice"
New-Item -ItemType Directory -Force "$old\logs", "$env:APPDATA\MusicRG" | Out-Null
Set-Content "$old\logs\rgtools.log" "registro"
Set-Content "$env:APPDATA\MusicRG\settings.json" '{ "widget_offset": 200 }'
Set-ItemProperty $run MusicRG "`"$old\musicrg.exe`" --autostart"
Add-Type -Namespace W -Name K -MemberDefinition '[DllImport("kernel32", CharSet=CharSet.Unicode)] public static extern IntPtr LoadLibraryExW(string f, IntPtr h, uint fl); [DllImport("kernel32")] public static extern bool FreeLibrary(IntPtr h);'
$dll = [W.K]::LoadLibraryExW("$old\musicrg_tap.dll", [IntPtr]::Zero, 1)
Assert ($dll -ne [IntPtr]::Zero) "la DLL antigua esta cargada"

Setup $Installer "/S /UPDATE"
Assert ((Test-Path "$new\musicrg.exe") -and (Test-Path "$new\musicrg_tap.dll") -and (Test-Path "$new\uninstall.exe")) "el programa esta en RG Tools"
Assert (-not (Test-Path "$old\musicrg.exe") -and -not (Test-Path "$old\uninstall.exe")) "y ya no en MusicRG"
Assert ((Target $menu) -eq "$new\musicrg.exe") "el menu Inicio apunta a la nueva"
Assert ((Target $desk) -eq "$new\musicrg.exe") "el escritorio apunta a la nueva"
Assert ((Get-ItemProperty $run).MusicRG -eq "`"$new\musicrg.exe`" --autostart") "arranca con Windows desde la nueva"
$un = @(Get-ItemProperty "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*" | Where-Object DisplayName -in "RG Tools", "MusicRG")
Assert ($un.Count -eq 1) "una sola app instalada"
Assert ($un[0].UninstallString -eq "`"$new\uninstall.exe`"") "se desinstala desde la nueva"

# La app pasa los datos al abrirse; la DLL ya no la usa nadie.
[void][W.K]::FreeLibrary($dll)
$app = Start-Process "$new\musicrg.exe" -ArgumentList "--autostart" -PassThru
for ($i = 0; $i -lt 40 -and -not (Test-Path "$env:APPDATA\RG Tools\settings.json"); $i++) { Start-Sleep -Milliseconds 500 }
if (-not $app.HasExited) { $app.Kill(); $app.WaitForExit() }
Assert ((Test-Path "$new\search.idx") -and (Test-Path "$new\logs\rgtools.log")) "indices y registro en la nueva"
Assert (Select-String "$env:APPDATA\RG Tools\settings.json" -Pattern "200" -Quiet) "los ajustes se conservan"
Assert (-not (Test-Path $old) -and -not (Test-Path "$env:APPDATA\MusicRG")) "no queda ninguna carpeta MusicRG"

# La siguiente actualizacion ya sale de la nueva, y desinstalar no deja el programa.
Setup $Installer "/S /UPDATE"
Assert ((Test-Path "$new\musicrg.exe") -and -not (Test-Path $old)) "otra actualizacion se queda en RG Tools"
Setup "$new\uninstall.exe" "/S"
for ($i = 0; $i -lt 40 -and ((Test-Path "$new\musicrg.exe") -or (Test-Path $menu)); $i++) { Start-Sleep -Milliseconds 500 }
Assert (-not (Test-Path "$new\musicrg.exe") -and -not (Test-Path $menu)) "se desinstala"
if ($script:fails) { exit 1 }
Write-Host "Todo bien."
