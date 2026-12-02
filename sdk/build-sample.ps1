$ErrorActionPreference = 'Stop'
$workspace = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$source = Join-Path $PSScriptRoot 'sample/counter.c'
$output = Join-Path $workspace 'target/plugin-sdk/counter'
[IO.Directory]::CreateDirectory($output) | Out-Null
$compiler = (Get-Command cl.exe).Source
Push-Location $output
try {
    & $compiler /nologo /LD /MT /W4 /WX /O2 $source /link /out:counter.dll
    if ($LASTEXITCODE) { throw '示例协议插件编译失败。' }
    $hash = (Get-FileHash -LiteralPath 'counter.dll' -Algorithm SHA256).Hash.ToLowerInvariant()
    $manifest = @{
        id = 'sdk-counter'
        name = 'SDK Counter'
        version = '0.0.0'
        target = 'x86_64-windows'
        abi_major = 1
        abi_minor = 0
        library = 'counter.dll'
        sha256 = $hash
        writable = $true
    }
    $path = Join-Path $output 'plugin.json'
    [IO.File]::WriteAllText($path, ($manifest | ConvertTo-Json))
    Get-Item -LiteralPath $path
} finally {
    Pop-Location
}
