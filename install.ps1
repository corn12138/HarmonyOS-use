param(
    [ValidateSet('codex','claude-code','claude-desktop','deepseek-harness','antigravity','generic')]
    [string]$Client,
    [string]$Version = 'v0.2.0-preview.1',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'HarmonyOS-use'),
    [string]$FromDir,
    [switch]$NoPath
)
$ErrorActionPreference = 'Stop'
if ($Version -notmatch '^v[0-9][a-zA-Z0-9.-]*$') { throw 'Invalid version tag.' }
if ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'This preview requires Windows x64. Use the source installation on other architectures.'
}
$archive = 'harmonyos-use-windows-x86_64.zip'
$root = [System.IO.Path]::GetFullPath($InstallDir)
$current = Join-Path $root 'current'
if ((Test-Path $current) -and !(Test-Path (Join-Path $current '.harmonyos-managed'))) {
    throw "Existing directory is not a HarmonyOS-use installation. Choose -InstallDir: $current"
}
[void][IO.Directory]::CreateDirectory($root)
$work = Join-Path $root ('.install-' + [Guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($work)
$locked = $null
try {
    $locked = [IO.File]::Open((Join-Path $root '.install.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
    foreach ($file in @($archive, "$archive.sha256")) {
        $output = Join-Path $work $file
        if ($FromDir) { Copy-Item -LiteralPath (Join-Path $FromDir $file) -Destination $output }
        else { Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/corn12138/HarmonyOS-use/releases/download/$Version/$file" -OutFile $output }
    }
    $digest = (Get-FileHash -Algorithm SHA256 (Join-Path $work $archive)).Hash
    $expected = ((Get-Content -Raw -LiteralPath (Join-Path $work "$archive.sha256")).Trim() -split '\s+')[0]
    if ($digest -ne $expected) { throw 'SHA-256 verification failed.' }
    $staged = Join-Path $work 'package'
    Expand-Archive -LiteralPath (Join-Path $work $archive) -DestinationPath $staged
    foreach ($file in @('hmos.exe','hm-mcp.exe','LICENSE')) {
        if (!(Test-Path (Join-Path $staged $file) -PathType Leaf)) { throw "Missing $file in package" }
    }
    Set-Content -LiteralPath (Join-Path $staged '.harmonyos-managed') -Value $digest
    $previous = Join-Path $root ('.previous-' + [Guid]::NewGuid().ToString('N'))
    $hadPackage = Test-Path $current
    if ($hadPackage) { [IO.Directory]::Move($current, $previous) }
    try { [IO.Directory]::Move($staged, $current) }
    catch { if ($hadPackage) { [IO.Directory]::Move($previous, $current) }; throw }
    if ($hadPackage) { Remove-Item -LiteralPath $previous -Recurse -Force }
} finally {
    if ($locked) { $locked.Dispose() }
    Remove-Item -LiteralPath $work -Recurse -Force
}
if (!$NoPath) {
    $entries = @(([Environment]::GetEnvironmentVariable('Path','User') -split ';') | Where-Object { $_ })
    if ($entries -notcontains $current) { [Environment]::SetEnvironmentVariable('Path', (($entries + $current) -join ';'), 'User') }
    if (($env:Path -split ';') -notcontains $current) { $env:Path = "$current;$env:Path" }
}
$program = Join-Path $current 'hmos.exe'
& $program --version
if ($LASTEXITCODE -ne 0) { throw 'Installed executable did not start.' }
Write-Output "Installed: $current"
if ($Client) {
    & $program setup $Client
    if ($LASTEXITCODE -ne 0) { throw 'Installation succeeded; client registration needs attention.' }
}
