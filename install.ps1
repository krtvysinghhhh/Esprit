# Supply an independently trusted digest for the new or previous executable.
[CmdletBinding(DefaultParameterSetName = 'Install')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Install')][string]$Binary,
    [Parameter(Mandatory, ParameterSetName = 'Rollback')][switch]$Rollback,
    [Parameter(Mandatory)][ValidatePattern('\A[0-9a-fA-F]{64}\z')][string]$Sha256,
    [Parameter(Mandatory)][string]$Prefix
)
$ErrorActionPreference = 'Stop'

function LocalPath([string]$Path) {
    if ($Path -match '^[\\/]{2}|://') { throw 'Local paths only' }
    $full = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    if ($full -notmatch '^[A-Za-z]:\\' -or [IO.DriveInfo]::new($full.Substring(0,3)).DriveType -eq 'Network') {
        throw 'Expected a local drive'
    }
    return $full
}

$dir = Join-Path (LocalPath $Prefix) 'bin'
$target = Join-Path $dir 'esprit.exe'
$previous = "$target.previous"
foreach ($path in @($dir, $target, $previous)) {
    if ((Test-Path -LiteralPath $path) -and
        ((Get-Item -Force -LiteralPath $path).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Refusing link: $path"
    }
}
$source = if ($Rollback) { $previous } else { LocalPath $Binary }
if (![IO.File]::Exists($source) -or !(Get-Item -LiteralPath $source).Length) {
    throw 'Expected a nonempty local binary'
}
[IO.Directory]::CreateDirectory($dir) | Out-Null
$stage = Join-Path $dir ([IO.Path]::GetRandomFileName())
[IO.File]::Copy($source, $stage, $false)
try {
    if ((Get-FileHash -LiteralPath $stage -Algorithm SHA256).Hash -ne $Sha256) {
        throw 'SHA-256 mismatch'
    }
    if ([IO.File]::Exists($target)) {
        [IO.File]::Replace($stage, $target, $previous)
    } else {
        [IO.File]::Move($stage, $target)
    }
    Write-Host "Installed $target"
} finally {
    [IO.File]::Delete($stage)
}
