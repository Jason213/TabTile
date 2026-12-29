# 在仓库根目录、Windows 上为一个架构打出发布产物：生成许可清单，构建，核对许可覆盖范围与编译产物一致，
# 再打按当前用户安装的安装包和免安装 zip。
# 用法：release.ps1 -Arch <arm64|x64> -AppName <名> -AppId <标识> -Version <版本> -Iscc <ISCC.exe 路径> -OutDir <目录> -WinSparkle <解压目录>
# 产物：<OutDir>\<AppName>-<Version>-windows-<Arch>-setup.exe 与同名 .zip。需要 PATH 里有 cargo、cargo-about 与 python。
param(
    [Parameter(Mandatory = $true)][ValidateSet('arm64', 'x64')][string]$Arch,
    [Parameter(Mandatory = $true)][string]$AppName,
    [Parameter(Mandatory = $true)][string]$AppId,
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$Iscc,
    [Parameter(Mandatory = $true)][string]$OutDir,
    [Parameter(Mandatory = $true)][string]$WinSparkle
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$target = @{ arm64 = 'aarch64-pc-windows-msvc'; x64 = 'x86_64-pc-windows-msvc' }[$Arch]
$architecture = @{ arm64 = 'arm64'; x64 = 'x64compatible' }[$Arch]
$products = @('tabtile.exe', 'tabtile-settings.exe')
$repo = (Get-Location).Path
$name = "$AppName-$Version-windows-$Arch"

if (-not (Test-Path -LiteralPath $Iscc -PathType Leaf)) { throw "ISCC.exe not found: $Iscc" }
$WinSparkle = (Resolve-Path -LiteralPath $WinSparkle).Path
$dllArch = @{ arm64 = 'ARM64'; x64 = 'x64' }[$Arch]
$dll = Join-Path $WinSparkle "$dllArch\Release\WinSparkle.dll"
if (-not (Test-Path -LiteralPath $dll -PathType Leaf)) { throw "WinSparkle.dll not found: $dll" }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path -LiteralPath $OutDir).Path
$work = Join-Path ([IO.Path]::GetTempPath()) "tabtile-release-$Arch-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $work | Out-Null
try {
    # 分发范围取自该目标的普通依赖（不含过程宏），许可原文由 cargo-about 解析。
    $tree = & cargo tree --locked --target $target -p tabtile -p tabtile-settings -e normal,no-proc-macro --prefix none --format '{p}'
    if ($LASTEXITCODE -ne 0) { throw "cargo tree failed (exit $LASTEXITCODE)" }
    [IO.File]::WriteAllLines((Join-Path $work 'cargo-tree.txt'), [string[]]$tree)
    foreach ($crate in 'app', 'settings') {
        & cargo about generate --locked --fail --target $target --format json --config packaging\windows\about.toml `
            --manifest-path "crates\$crate\Cargo.toml" --output-file "$work\$crate-licenses.json"
        if ($LASTEXITCODE -ne 0) { throw "cargo about failed for $crate (exit $LASTEXITCODE)" }
    }
    # 用 UTF-8 模式运行：脚本会打印中文进度，输出被重定向时 Python 默认用系统 ANSI 代码页编码，英文系统（cp1252）上会因无法编码中文而退出。
    & python -X utf8 -B packaging\windows\licenses.py $work $Arch $WinSparkle
    if ($LASTEXITCODE -ne 0) { throw "licenses.py failed (exit $LASTEXITCODE)" }

    Write-Output "Building $target"
    $build = & cargo build --locked --release --target $target --target-dir target --bins -p tabtile -p tabtile-settings --message-format=json-render-diagnostics
    if ($LASTEXITCODE -ne 0) {
        $exitCode = $LASTEXITCODE
        $build | ForEach-Object { (ConvertFrom-Json -InputObject $_).message.rendered }
        throw "Cargo build failed for $target (exit $exitCode)"
    }

    # 实际编进产品的第三方包必须与许可清单的范围完全一致，多了少了都算失败。
    $compiled = @($build | ForEach-Object {
        $artifact = ConvertFrom-Json -InputObject $_
        if ($artifact.reason -eq 'compiler-artifact' -and
            $artifact.package_id -notlike 'path+*' -and
            $artifact.filenames -like "*\target\$target\release\*.rlib") {
            $artifact.package_id
        }
    } | Sort-Object -Unique)
    $expected = @(Get-Content -LiteralPath "$work\license-packages.txt" | Sort-Object -Unique)
    $difference = Compare-Object -ReferenceObject $expected -DifferenceObject $compiled
    if ($difference) { throw "License coverage mismatch for ${target}: $($difference | Out-String)" }
    Write-Output "$target compiler_artifacts=$($compiled.Count) cargo_tree=$($expected.Count) differences=0"

    $payload = Join-Path $work 'payload'
    New-Item -ItemType Directory -Path $payload | Out-Null
    foreach ($product in $products) {
        Copy-Item -LiteralPath "$repo\target\$target\release\$product" -Destination $payload
    }
    Copy-Item -LiteralPath "$work\THIRD-PARTY-LICENSES", "$repo\LICENSE", "$repo\NOTICE" -Destination $payload

    # 安装版用 DLL 区分于免安装版，不能把它放进共享的 payload。
    & $Iscc "/O$work" "/F$name-setup" "--define=AppId=$AppId" "--define=AppName=$AppName" "--define=AppVersion=$Version" `
        "--define=Architecture=$architecture" "--define=Payload=$payload" "--define=WinSparkle=$dll" "$repo\packaging\windows\tabtile.iss"
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed for $target (exit $LASTEXITCODE)" }

    Compress-Archive -Path "$payload\*" -DestinationPath "$work\$name.zip"
    $zip = [System.IO.Compression.ZipFile]::OpenRead("$work\$name.zip")
    try {
        if ($zip.Entries.Name -contains 'WinSparkle.dll') { throw "Unexpected WinSparkle.dll in $name.zip" }
    }
    finally {
        $zip.Dispose()
    }
    Copy-Item -LiteralPath "$work\$name-setup.exe", "$work\$name.zip" -Destination $OutDir
}
finally {
    Remove-Item -LiteralPath $work -Recurse -Force
}
