[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $Wix,
    [Parameter(Mandatory)]
    [string] $RuntimeDll
)

$ErrorActionPreference = 'Stop'
$workspace = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$wixPath = (Resolve-Path -LiteralPath $Wix).Path
$runtimePath = (Resolve-Path -LiteralPath $RuntimeDll).Path
if ([IO.Path]::GetFileName($runtimePath) -ne 'vcruntime140.dll') {
    throw '请选择 x64 Visual Studio Redist 目录下的 vcruntime140.dll。'
}

Push-Location $workspace
try {
    cargo +stable build --release --locked
    if ($LASTEXITCODE) { throw 'WireHub 构建失败。' }

    $metadata = cargo +stable metadata --no-deps --locked --format-version 1 | ConvertFrom-Json
    if ($LASTEXITCODE) { throw '无法读取 Cargo 版本。' }
    $version = ($metadata.packages | Where-Object name -eq 'wirehub').version
    # Windows Installer uses a three-part numeric product version, while the file name keeps the suffix.
    $msiVersion = $version -replace '-dev\.?\d+$', ''
    if ($msiVersion -notmatch '^\d+\.\d+\.\d+$') { throw "MSI 版本格式无效：$version" }

    $executable = (Resolve-Path 'target/release/wirehub.exe').Path
    $icon = (Resolve-Path 'app/assets/wirehub.ico').Path
    $output = Join-Path $workspace 'target/installer'
    [IO.Directory]::CreateDirectory($output) | Out-Null
    $installer = Join-Path $output "WireHub-$version-x64.msi"
    $arguments = @(
        'build', '-arch', 'x64', '-pdbtype', 'none',
        '-d', "ProductVersion=$msiVersion", '-d', "Executable=$executable", '-d', "Runtime=$runtimePath",
        '-d', "AppIcon=$icon",
        '-o', $installer, (Join-Path $PSScriptRoot 'wirehub.wxs')
    )
    & $wixPath @arguments
    if ($LASTEXITCODE) { throw 'MSI 打包失败。' }
    Get-FileHash -LiteralPath $installer -Algorithm SHA256
} finally {
    Pop-Location
}
