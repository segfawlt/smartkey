param(
    [switch]$User
)

$ErrorActionPreference = "Stop"

$InstalledCli = if ([string]::IsNullOrWhiteSpace($env:ProgramFiles)) {
    $null
} else {
    Join-Path $env:ProgramFiles "SmartKey\smartkey.exe"
}
$UserCli = if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
    $null
} else {
    Join-Path $env:LOCALAPPDATA "Programs\SmartKey\smartkey.exe"
}
$LocalCli = Join-Path $PSScriptRoot "smartkey.exe"

if (Test-Path -LiteralPath $LocalCli) {
    $Cli = $LocalCli
} elseif ($InstalledCli -and (Test-Path -LiteralPath $InstalledCli)) {
    $Cli = $InstalledCli
} elseif ($UserCli -and (Test-Path -LiteralPath $UserCli)) {
    $Cli = $UserCli
} else {
    [Console]::Error.WriteLine("error: smartkey.exe not found")
    exit 1
}

$CliArgs = @("uninstall")
if ($User) {
    $CliArgs += "--user"
}

& $Cli @CliArgs
exit $LASTEXITCODE
