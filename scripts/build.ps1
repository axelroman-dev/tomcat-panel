# Compila Tomcat Panel para Windows y Linux desde Windows, y deja los ejecutables en dist/.
# Uso: scripts\build.ps1 [opciones]   (scripts\build.ps1 -h para ver las opciones)
#
# Versión para PowerShell de scripts/build.sh. Diferencias:
#  - Windows se compila nativo con MSVC (x86_64-pc-windows-msvc) y la CRT enlazada estática,
#    así el .exe no pide vcruntime140.dll.
#  - Linux (normal y musl) se compila con cargo-zigbuild, que usa Zig como compilador cruzado.
#  - Las revisiones de los ejecutables (tipo, glibc, estático, DLL) se hacen leyendo sus
#    cabeceras desde PowerShell, sin file ni objdump. Los de Linux se prueban con WSL si está.
#Requires -Version 7.0

param(
    [Alias('l')][switch]$Linux,
    [Alias('m')][switch]$Musl,
    [Alias('w')][switch]$Windows,
    [Alias('a')][switch]$All,
    [Alias('t')][switch]$Test,
    [Alias('c')][switch]$Clean,
    [Alias('s')][switch]$Strict,
    [Alias('o')][string]$Out = 'dist',
    [Alias('d')][switch]$Doctor,
    [Alias('h')][switch]$Help
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$LINUX_TARGET = 'x86_64-unknown-linux-gnu'
$MUSL_TARGET = 'x86_64-unknown-linux-musl'
$WINDOWS_TARGET = 'x86_64-pc-windows-msvc'
# DLL que trae cualquier Windows: el .exe no debe pedir otras (además de las api-ms-win-core-*).
$WINDOWS_DLLS = @('advapi32', 'bcrypt', 'bcryptprimitives', 'crypt32', 'gdi32', 'iphlpapi', 'kernel32',
    'msvcrt', 'ncrypt', 'ntdll', 'ole32', 'oleaut32', 'pdh', 'powrprof', 'psapi', 'secur32', 'shell32',
    'user32', 'userenv', 'ws2_32')

function Show-Usage {
    @'
Compila Tomcat Panel y deja los ejecutables en dist/.

Uso: scripts\build.ps1 [opciones]

Qué compilar (se pueden combinar; sin ninguna, solo Windows):
  -l, -Linux         el ejecutable de Linux (x86_64), enlazado a glibc (con cargo-zigbuild)
  -m, -Musl          el ejecutable de Linux estático (musl): corre en cualquier
                     distribución, también las antiguas. El recomendado para servidores
  -w, -Windows       el ejecutable de Windows (x86_64, con MSVC)
  -a, -All           los tres

Opciones:
  -t, -Test          corre las pruebas antes de compilar; si fallan, no compila
  -c, -Clean         borra lo compilado antes, para empezar de cero
  -s, -Strict        no compila si hay cambios sin commit
  -o, -Out CARPETA   dónde dejar los ejecutables (por defecto dist/)
  -d, -Doctor        solo revisa qué está instalado y qué falta, sin compilar.
                     Sin destinos revisa lo necesario para los tres
  -h, -Help          muestra esta ayuda

Para Linux hace falta Zig y cargo-zigbuild:
  winget install zig.zig
  cargo install --locked cargo-zigbuild

Ejemplos:
  scripts\build.ps1 -d               qué falta instalar para compilar todo
  scripts\build.ps1                  solo Windows
  scripts\build.ps1 -a               Windows, Linux y Linux estático
  scripts\build.ps1 -m -w            para servidores: Linux estático y Windows
  scripts\build.ps1 -t -s            para publicar una versión
'@
}

# Mensajes con color solo si la salida es una terminal.
if ([Console]::IsOutputRedirected) { $R = ''; $G = ''; $Y = ''; $B = ''; $N = '' }
else { $e = [char]27; $R = "$e[31m"; $G = "$e[32m"; $Y = "$e[33m"; $B = "$e[1m"; $N = "$e[0m" }
function Step([string]$msg) { Write-Host ""; Write-Host "$B==> $msg$N" }
function Ok([string]$msg) { Write-Host "  $G✓$N $msg" }
function Warn([string]$msg) { Write-Host "  $Y!$N $msg" }
function Fail([string]$msg) { throw [System.Management.Automation.RuntimeException]::new("FAIL:$msg") }
function Has([string]$cmd) { [bool](Get-Command $cmd -ErrorAction SilentlyContinue) }

# ---------- Lectura de cabeceras de ejecutables ----------

# ELF: devuelve si es x86-64 de 64 bits, si es estático (sin PT_INTERP) y la glibc más nueva que pide.
function Get-ElfInfo([string]$path) {
    $b = [IO.File]::ReadAllBytes($path)
    $info = [ordered]@{ IsX64 = $false; IsStatic = $false; Glibc = $null }
    if ($b.Length -lt 64 -or $b[0] -ne 0x7F -or $b[1] -ne 0x45 -or $b[2] -ne 0x4C -or $b[3] -ne 0x46) { return $info }
    # Clase 2 = 64 bits, datos 1 = little endian, máquina 0x3E = x86-64.
    $info.IsX64 = ($b[4] -eq 2 -and $b[5] -eq 1 -and [BitConverter]::ToUInt16($b, 0x12) -eq 0x3E)
    if (-not $info.IsX64) { return $info }
    $phoff = [BitConverter]::ToUInt64($b, 0x20)
    $phentsize = [BitConverter]::ToUInt16($b, 0x36)
    $phnum = [BitConverter]::ToUInt16($b, 0x38)
    $interp = $false
    for ($i = 0; $i -lt $phnum; $i++) {
        if ([BitConverter]::ToUInt32($b, [int]($phoff + $i * $phentsize)) -eq 3) { $interp = $true; break }
    }
    $info.IsStatic = -not $interp
    $text = [Text.Encoding]::GetEncoding('ISO-8859-1').GetString($b)
    $versions = [regex]::Matches($text, 'GLIBC_(\d+(?:\.\d+)+)') | ForEach-Object { [version]$_.Groups[1].Value }
    if ($versions) { $info.Glibc = ($versions | Sort-Object -Unique | Select-Object -Last 1).ToString() }
    return $info
}

# PE: devuelve si es PE32+ x86-64 y las DLL que importa (normales y de carga diferida).
function Get-PeInfo([string]$path) {
    $b = [IO.File]::ReadAllBytes($path)
    $info = [ordered]@{ IsX64 = $false; Dlls = @() }
    if ($b.Length -lt 64 -or $b[0] -ne 0x4D -or $b[1] -ne 0x5A) { return $info }
    $pe = [BitConverter]::ToInt32($b, 0x3C)
    if ($pe -lt 0 -or $pe + 24 -ge $b.Length -or [BitConverter]::ToUInt32($b, $pe) -ne 0x00004550) { return $info }
    $machine = [BitConverter]::ToUInt16($b, $pe + 4)
    $nsec = [BitConverter]::ToUInt16($b, $pe + 6)
    $optSize = [BitConverter]::ToUInt16($b, $pe + 20)
    $opt = $pe + 24
    $info.IsX64 = ($machine -eq 0x8664 -and [BitConverter]::ToUInt16($b, $opt) -eq 0x20B)
    if (-not $info.IsX64) { return $info }

    $sections = for ($i = 0; $i -lt $nsec; $i++) {
        $s = $opt + $optSize + $i * 40
        [pscustomobject]@{
            Va = [BitConverter]::ToUInt32($b, $s + 12)
            Size = [Math]::Max([BitConverter]::ToUInt32($b, $s + 8), [BitConverter]::ToUInt32($b, $s + 16))
            Raw = [BitConverter]::ToUInt32($b, $s + 20)
        }
    }
    $toOffset = {
        param([uint32]$rva)
        foreach ($s in $sections) { if ($rva -ge $s.Va -and $rva -lt $s.Va + $s.Size) { return [int]($rva - $s.Va + $s.Raw) } }
        return -1
    }
    $readName = {
        param([int]$off)
        $end = $off
        while ($end -lt $b.Length -and $b[$end] -ne 0) { $end++ }
        [Text.Encoding]::ASCII.GetString($b, $off, $end - $off)
    }

    $dlls = [Collections.Generic.List[string]]::new()
    # Directorio 1: importaciones (descriptores de 20 bytes, nombre en +12).
    # Directorio 13: carga diferida (descriptores de 32 bytes, nombre en +4).
    foreach ($dir in @(@{ Index = 1; Len = 20; NameAt = 12 }, @{ Index = 13; Len = 32; NameAt = 4 })) {
        $rva = [BitConverter]::ToUInt32($b, $opt + 112 + $dir.Index * 8)
        if ($rva -eq 0) { continue }
        $off = & $toOffset $rva
        if ($off -lt 0) { continue }
        while ($off + $dir.Len -le $b.Length) {
            $nameRva = [BitConverter]::ToUInt32($b, $off + $dir.NameAt)
            if ($nameRva -eq 0) { break }
            $nameOff = & $toOffset $nameRva
            if ($nameOff -ge 0) { $dlls.Add((& $readName $nameOff)) }
            $off += $dir.Len
        }
    }
    $info.Dlls = @($dlls | ForEach-Object { $_.ToLowerInvariant() -replace '\.dll$', '' } | Sort-Object -Unique)
    return $info
}

# Prueba un ejecutable de Linux con WSL: $true arranca, $false no arranca, $null no hay WSL para probar.
function Test-LinuxRun([string]$path) {
    if (-not (Has 'wsl')) { return $null }
    & wsl -e true *> $null
    if ($LASTEXITCODE -ne 0) { return $null }
    $unix = (& wsl -e wslpath -a ($path -replace '\\', '/') 2>$null | Select-Object -First 1)
    if (-not $unix) { return $null }
    & wsl -e $unix.Trim() --help *> $null
    return ($LASTEXITCODE -eq 0)
}

function Format-Size([long]$bytes) {
    if ($bytes -ge 1MB) { '{0:N1}M' -f ($bytes / 1MB) } else { '{0:N0}K' -f ($bytes / 1KB) }
}

function Invoke-Cargo([string[]]$cargoArgs, [string]$errMsg) {
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { Fail $errMsg }
}

# ---------- Programa ----------

if ($Help) { Show-Usage; exit 0 }
if ($All) { $Linux = $true; $Musl = $true; $Windows = $true }
# -Doctor sin destinos revisa lo necesario para los tres; compilar sin destinos es solo Windows.
if (-not ($Linux -or $Musl -or $Windows)) { if ($Doctor) { $Linux = $true; $Musl = $true }; $Windows = $true }
if (-not $Out) { Show-Usage; Write-Host ""; Write-Error '-Out necesita una carpeta.'; exit 1 }

$exitCode = 0
$savedRustflags = $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS
Push-Location (Join-Path $PSScriptRoot '..')
# Ruta absoluta desde la carpeta del proyecto: los métodos de .NET ([IO.File]…) resuelven las
# relativas desde la carpeta del proceso, que no es la de PowerShell.
$Out = [IO.Path]::GetFullPath($Out, (Get-Location).Path)
try {
    # ---------- Validaciones antes de compilar ----------

    # Revisa todo sin detenerse y al final muestra la lista completa, como "flutter doctor":
    # así se ve de una vez todo lo que falta, cada cosa con el comando para instalarla.
    Step 'Revisando lo necesario'
    if (-not ($IsWindows -or $env:OS -eq 'Windows_NT')) { Fail 'este script corre en Windows. En Linux usa: scripts/build.sh' }
    $missing = 0
    function Check-Ok([string]$msg) { Write-Host "  $G[✓]$N $msg" }
    function Check-Warn([string]$msg) { Write-Host "  $Y[!]$N $msg" }
    function Check-Missing([string]$msg, [string[]]$fix) {
        Write-Host "  $R[✗]$N $msg"
        foreach ($line in $fix) { Write-Host "      → $line" }
        $script:missing++
    }

    $arch = $env:PROCESSOR_ARCHITECTURE
    if ($arch -ne 'AMD64') { Check-Warn "este equipo es ${arch}: los ejecutables se compilan para x86_64 igual." }

    $hasCargo = Has 'cargo'
    $hasRustup = Has 'rustup'
    if ($hasCargo) { Check-Ok ("Rust " + ((& rustc --version) -split ' ')[1]) }
    else { Check-Missing 'Rust (cargo)' @('winget install Rustlang.Rustup   (o desde https://rustup.rs)') }
    if (-not $hasRustup) {
        if ($hasCargo) { Check-Missing 'rustup, que instala los destinos de Windows y Linux' @('winget install Rustlang.Rustup   (o desde https://rustup.rs)') }
    }

    $version = Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"(.*)"' |
        Select-Object -First 1 | ForEach-Object { $_.Matches[0].Groups[1].Value }
    if ($version) { Check-Ok "Tomcat Panel $version" }
    else { Check-Missing 'la versión en Cargo.toml' @('revisa que Cargo.toml tenga una línea version = "x.y.z"') }

    # Sin rustup no se puede preguntar qué destinos hay: se dan por faltantes, con su comando.
    $installed = @()
    if ($hasRustup) { $installed = @(& rustup target list --installed) }
    function Check-Target([string]$t, [string]$what) {
        if ($installed -contains $t) { Check-Ok "destino de $what ($t)" }
        else { Check-Missing "destino de $what ($t)" @("rustup target add $t") }
    }

    if ($Windows) {
        Check-Target $WINDOWS_TARGET 'Windows'
        # MSVC: el enlazador viene con las herramientas de C++ de Visual Studio, y las bibliotecas
        # de Windows (kernel32.lib…) con el Windows SDK. Hacen falta los dos.
        $vsDir = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer'
        $vswhere = Join-Path $vsDir 'vswhere.exe'
        $instances = @()
        if (Test-Path $vswhere) {
            # -all incluye las instalaciones incompletas, para decir que hay que terminarlas.
            $instances = @(& $vswhere -all -products * -format json | ConvertFrom-Json)
        }
        $withVc = @(& { if (Test-Path $vswhere) { & $vswhere -all -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath } })
        $sdk = @(Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\Lib\*\um\x64\kernel32.lib" -ErrorAction SilentlyContinue)
        $vsInst = $instances | Where-Object { $withVc -contains $_.installationPath } | Select-Object -First 1
        if (-not $vsInst) { $vsInst = $instances | Select-Object -First 1 }
        $modify = if ($vsInst) {
            "& `"$vsDir\setup.exe`" modify --installPath `"$($vsInst.installationPath)`" --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended --passive   (pide permisos de administrador)"
        }
        if (-not $vsInst) {
            Check-Missing 'herramientas de C++ de Visual Studio (enlazador MSVC) y Windows SDK, para el de Windows' @(
                'winget install Microsoft.VisualStudio.2022.BuildTools --override "--passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"')
        } elseif ($withVc.Count -eq 0) {
            Check-Missing "herramientas de C++ en $($vsInst.displayName): está instalado, pero sin el componente de C++" @($modify)
        } elseif (-not $vsInst.isComplete) {
            Check-Missing "$($vsInst.displayName): la instalación quedó incompleta" @($modify, 'o abre el Visual Studio Installer y elige Reparar o Modificar')
        } elseif ($sdk.Count -eq 0) {
            Check-Missing "Windows SDK, con las bibliotecas de Windows para enlazar ($($vsInst.displayName) está, pero sin el SDK)" @($modify)
        } else {
            Check-Ok "herramientas de C++ ($($vsInst.displayName)) y Windows SDK"
        }
    }
    if ($Linux) { Check-Target $LINUX_TARGET 'Linux' }
    if ($Musl) { Check-Target $MUSL_TARGET 'Linux estático' }
    if ($Linux -or $Musl) {
        if (Has 'zig') { Check-Ok ("Zig " + (& zig version)) }
        else { Check-Missing 'Zig, que compila para Linux desde Windows' @('winget install zig.zig') }
        $hasZigbuild = $false
        if ($hasCargo) { & cargo zigbuild --help *> $null; $hasZigbuild = ($LASTEXITCODE -eq 0) }
        if ($hasZigbuild) { Check-Ok 'cargo-zigbuild' }
        else { Check-Missing 'cargo-zigbuild, para los de Linux' @('cargo install --locked cargo-zigbuild') }
        $wslOk = $false
        if (Has 'wsl') { & wsl -e true *> $null; $wslOk = ($LASTEXITCODE -eq 0) }
        if ($wslOk) { Check-Ok 'WSL, para probar que los de Linux arranquen' }
        else { Check-Warn 'sin WSL: los de Linux se compilan igual, pero no se puede probar que arranquen (wsl --install)' }
    }

    if ((Has 'git') -and ((& git rev-parse --git-dir 2>$null) -and $LASTEXITCODE -eq 0)) {
        $commit = (& git rev-parse --short HEAD).Trim()
        if (& git status --porcelain) {
            if ($Strict) { Check-Missing "código sin cambios pendientes (-Strict), en el commit $commit" @('haz el commit o quita -Strict') }
            else { Check-Warn "hay cambios sin commit: el ejecutable no corresponde exactamente a $commit" }
        } else {
            Check-Ok "código en el commit $commit, sin cambios pendientes"
        }
    }

    # Espacio libre: una compilación de cero ocupa varios GB en target/.
    $drive = (Get-Location).Drive
    if ($drive -and $null -ne $drive.Free) {
        $freeGb = [int][Math]::Floor($drive.Free / 1GB)
        if ($freeGb -lt 3) { Check-Warn "quedan $freeGb GB libres: puede no alcanzar para compilar." }
        else { Check-Ok "$freeGb GB libres" }
    }

    # La carpeta de salida solo se crea si se va a compilar.
    if (-not $Doctor) {
        $outOk = $true
        try {
            New-Item -ItemType Directory -Force -Path $Out | Out-Null
            $probe = Join-Path $Out ".write-test-$PID"
            [IO.File]::WriteAllText($probe, '')
            Remove-Item $probe -Force
        } catch { $outOk = $false }
        if ($outOk) { Check-Ok "carpeta de salida $Out" }
        else { Check-Missing "carpeta de salida ${Out}: no pude crearla o escribir en ella" @('usa otra con -Out CARPETA') }
    }

    Write-Host ""
    if ($missing -gt 0) {
        $cuantas = if ($missing -eq 1) { 'falta 1 cosa (marcada con ✗)' } else { "faltan $missing cosas (marcadas con ✗)" }
        Fail "$cuantas. Instala lo que falta y vuelve a correr el script."
    }
    if ($Doctor) { Write-Host "  ${G}Está todo lo necesario para compilar.$N"; return }

    # ---------- Compilar ----------

    if ($Clean) {
        Step 'Borrando lo compilado'
        Invoke-Cargo @('clean') 'no pude borrar lo compilado.'
    }

    if ($Test) {
        Step 'Corriendo las pruebas'
        Invoke-Cargo @('test', '--release', '-q') 'las pruebas fallaron: no compilo.'
        Ok 'pruebas bien'
    }

    $built = [Collections.Generic.List[string]]::new()

    if ($Linux) {
        Step 'Compilando para Linux'
        Invoke-Cargo @('zigbuild', '--release', '--target', $LINUX_TARGET) 'falló la compilación para Linux.'
        $src = "target/$LINUX_TARGET/release/tomcat-panel"
        $dst = Join-Path $Out "tomcat-panel-$version-linux-x86_64"
        Copy-Item $src $dst -Force
        # Validar: que sea un ejecutable de Linux y qué glibc pide como mínimo.
        $elf = Get-ElfInfo $dst
        if (-not $elf.IsX64) { Fail "$dst no es un ejecutable de Linux x86_64." }
        if ($elf.Glibc) {
            Ok "pide glibc $($elf.Glibc) o más nueva: corre en distribuciones con esa versión o superior"
            Warn 'para servidores con una distribución más antigua, usa -Musl'
        }
        $run = Test-LinuxRun (Resolve-Path $dst).Path
        if ($null -eq $run) { Warn 'no hay WSL: no pude probar que arranque.' }
        elseif (-not $run) { Fail "$dst no arranca en WSL." }
        else { Ok 'arranca (en WSL)' }
        $built.Add($dst)
    }

    if ($Musl) {
        Step 'Compilando para Linux estático (musl)'
        Invoke-Cargo @('zigbuild', '--release', '--target', $MUSL_TARGET) 'falló la compilación para Linux estático.'
        $src = "target/$MUSL_TARGET/release/tomcat-panel"
        $dst = Join-Path $Out "tomcat-panel-$version-linux-x86_64-musl"
        Copy-Item $src $dst -Force
        $elf = Get-ElfInfo $dst
        if (-not $elf.IsX64) { Fail "$dst no es un ejecutable de Linux x86_64." }
        if (-not $elf.IsStatic) { Fail "$dst no quedó estático: dependería de las bibliotecas del servidor." }
        Ok 'estático: no depende de la glibc del servidor'
        $run = Test-LinuxRun (Resolve-Path $dst).Path
        if ($null -eq $run) { Warn 'no hay WSL: no pude probar que arranque.' }
        elseif (-not $run) { Fail "$dst no arranca en WSL." }
        else { Ok 'arranca (en WSL)' }
        $built.Add($dst)
    }

    if ($Windows) {
        Step 'Compilando para Windows'
        # CRT estática solo para este destino, para que el .exe no pida vcruntime140.dll.
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
        Invoke-Cargo @('build', '--release', '--target', $WINDOWS_TARGET) 'falló la compilación para Windows.'
        $src = "target/$WINDOWS_TARGET/release/tomcat-panel.exe"
        $dst = Join-Path $Out "tomcat-panel-$version-windows-x86_64.exe"
        Copy-Item $src $dst -Force
        # Validar: que sea un .exe de 64 bits y que solo pida DLL de Windows.
        $pe = Get-PeInfo $dst
        if (-not $pe.IsX64) { Fail "$dst no es un ejecutable de Windows de 64 bits." }
        Ok 'ejecutable de Windows de 64 bits'
        $extra = @($pe.Dlls | Where-Object { $WINDOWS_DLLS -notcontains $_ -and $_ -notlike 'api-ms-win-core-*' } |
            ForEach-Object { "$_.dll" })
        if ($extra.Count -gt 0) {
            Fail ("el .exe pide DLL que no vienen con Windows: " + ($extra -join ' ') + ". Revisa que la CRT quede estática (+crt-static).")
        }
        Ok 'solo usa DLL que vienen con Windows'
        & (Resolve-Path $dst).Path --help *> $null
        if ($LASTEXITCODE -ne 0) { Fail "$dst no arranca en este equipo." }
        Ok 'arranca'
        $built.Add($dst)
    }

    # ---------- Resumen ----------

    Step 'Listo'
    # Las sumas cubren todos los ejecutables de esta versión que hay en la carpeta, no solo los de ahora.
    # Mismo formato que sha256sum, para comprobarlas con "sha256sum -c" en Linux.
    $sums = Join-Path $Out 'SHA256SUMS.txt'
    $lines = Get-ChildItem -Path $Out -File -Filter "tomcat-panel-$version-*" | Sort-Object Name | ForEach-Object {
        '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant(), $_.Name
    }
    [IO.File]::WriteAllText((Join-Path (Resolve-Path $Out).Path 'SHA256SUMS.txt'), (($lines -join "`n") + "`n"))
    foreach ($f in $built) {
        $item = Get-Item $f
        Write-Host ("  {0}  ({1})" -f $item.FullName, (Format-Size $item.Length))
    }
    Write-Host ("  {0}  (sumas SHA-256, para comprobar la copia)" -f (Resolve-Path $sums).Path)
}
catch {
    $msg = $_.Exception.Message
    if ($msg.StartsWith('FAIL:')) { $msg = $msg.Substring(5) }
    # Por el host de PowerShell, como el resto de la salida: escribir directo en la consola
    # usa su página de códigos y cambia ✗ por "?".
    $Host.UI.WriteErrorLine("Error: $msg")
    $exitCode = 1
}
finally {
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = $savedRustflags
    Pop-Location
}
exit $exitCode
