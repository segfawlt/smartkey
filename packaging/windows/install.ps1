param(
    [switch]$User
)

$ErrorActionPreference = "Stop"

$Cli = Join-Path $PSScriptRoot "smartkey.exe"
$Dll = Join-Path $PSScriptRoot "smartkey_tsf.dll"

if (-not (Test-Path -LiteralPath $Cli)) {
    [Console]::Error.WriteLine("error: smartkey.exe not found next to install.ps1")
    exit 1
}
if (-not (Test-Path -LiteralPath $Dll)) {
    [Console]::Error.WriteLine("error: smartkey_tsf.dll not found next to install.ps1")
    exit 1
}

$CliArgs = @("install", "--dll", $Dll)
if ($User) {
    $CliArgs += "--user"
}

& $Cli @CliArgs
exit $LASTEXITCODE
