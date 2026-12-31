# Собирает target\Boxfish-Setup-<версия>.exe: релизную программу и установщик
# Inno Setup. Только для Windows, за пределами target ничего не меняет.
#
#   powershell -ExecutionPolicy Bypass -File scripts\windows-installer.ps1
$ErrorActionPreference = 'Stop'

function Stop-Build([string]$message) {
    [Console]::Error.WriteLine($message)
    exit 1
}

# cargo и ISCC пишут ход работы в stderr: это не ошибка, о ней говорит код выхода.
function Invoke-Tool([string]$tool, [string[]]$arguments) {
    $ErrorActionPreference = 'Continue'
    & $tool @arguments
    if ($LASTEXITCODE -ne 0) {
        Stop-Build "Не получилось: $tool завершился с кодом $LASTEXITCODE"
    }
}

function Find-Iscc {
    $folders = @(
        "$env:LOCALAPPDATA\Programs",
        ${env:ProgramFiles(x86)},
        $env:ProgramFiles
    )
    foreach ($folder in $folders) {
        if ($folder) {
            $path = Join-Path $folder 'Inno Setup 6\ISCC.exe'
            if (Test-Path -LiteralPath $path) { return $path }
        }
    }
    $found = Get-Command ISCC.exe -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($found) { return $found.Source }
}

function Build-Installer {
    $version = Select-String -Path Cargo.toml -Pattern '^version = "(.*)"$' |
        Select-Object -First 1 |
        ForEach-Object { $_.Matches[0].Groups[1].Value }
    if (-not $version) { Stop-Build 'В Cargo.toml не нашлась версия' }

    foreach ($file in 'LICENSE', 'THIRD-PARTY-LICENSES.txt') {
        if (-not (Test-Path -LiteralPath $file)) {
            Stop-Build "Нет файла $file, без него установщик не собирается (cargo run -p licenses)"
        }
    }

    $iscc = Find-Iscc
    if (-not $iscc) {
        Stop-Build ("Не найден компилятор Inno Setup 6 (ISCC.exe). Установи его: " +
            "winget install --id JRSoftware.InnoSetup -e, или с https://jrsoftware.org/isdl.php")
    }

    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    $target = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($target)

    # Программа со статической библиотекой C++: на чистой Windows нет
    # vcruntime140.dll. Флаг только для этой сборки; с --target она лежит
    # отдельно и не заставляет пересобирать обычную.
    $triple = 'x86_64-pc-windows-msvc'
    $flag = '-Ctarget-feature=+crt-static'
    $rustflags = $env:RUSTFLAGS
    $encoded = $env:CARGO_ENCODED_RUSTFLAGS

    # В сообщениях о панике остаются пути к исходникам. Папки этого компьютера
    # в них заменяются; более поздний префикс побеждает более ранний.
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
    $remap = @(
        "--remap-path-prefix=$cargoHome=\cargo",
        "--remap-path-prefix=$rustupHome=\rustup",
        "--remap-path-prefix=$((Get-Location).ProviderPath)=\boxfish"
    )
    if ($env:CARGO_TARGET_DIR) { $remap += "--remap-path-prefix=$target=\target" }

    # Через CARGO_ENCODED_RUSTFLAGS: в путях бывают пробелы.
    $flags = @(if ($encoded) {
        $encoded -split [char]0x1f
    } else {
        "$rustflags" -split '\s+' | Where-Object { $_ }
    })
    try {
        $env:CARGO_ENCODED_RUSTFLAGS = ($flags + $flag + $remap) -join [char]0x1f
        Invoke-Tool cargo @('build', '--release', '-p', 'boxfish', '--target', $triple)
    } finally {
        $env:CARGO_ENCODED_RUSTFLAGS = $encoded
    }
    $exe = Join-Path $target "$triple\release\boxfish.exe"

    # Собираем в стороне, чтобы неудачная сборка не тронула прежний установщик.
    $work = Join-Path $target "windows-installer.$PID"
    New-Item -ItemType Directory -Force $work | Out-Null
    try {
        Invoke-Tool $iscc @('/Q', "/DVersion=$version", "/DExe=$exe", "/O$work", 'installer\boxfish.iss')
        $name = "Boxfish-Setup-$version.exe"
        $setup = Join-Path $target $name
        Move-Item -Force -LiteralPath (Join-Path $work $name) -Destination $setup
    } finally {
        Remove-Item -Recurse -Force -LiteralPath $work
    }
    Write-Host "Готово: $setup"
}

Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    Build-Installer
} finally {
    Pop-Location
}
