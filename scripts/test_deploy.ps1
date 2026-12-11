# Run the installer from another project, with Cargo confined to a disposable fixture.
$ErrorActionPreference = 'Stop'
$fixture = Join-Path ([System.IO.Path]::GetTempPath()) ([guid]::NewGuid())
$project = Join-Path $fixture 'ReCast project'
$caller = Join-Path $fixture 'caller project'
New-Item -ItemType Directory -Path $project, $caller | Out-Null
try {
    $script = Join-Path $project 'deploy.ps1'
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../deploy.ps1') -Destination $script
    $failCopy = $false
    $buildContents = 'fixture'
    function Copy-Item {
        [CmdletBinding()]
        param([string]$LiteralPath, [string]$Destination, [switch]$Force)
        if ($failCopy) {
            [IO.File]::WriteAllText($Destination, 'partial copy')
            throw 'fixture copy interrupted'
        }
        Microsoft.PowerShell.Management\Copy-Item @PSBoundParameters
    }
    function cargo {
        if ((Get-Location).Path -ne $project) { throw "Cargo ran outside ReCast" }
        $index = [array]::IndexOf($args, '--target-dir')
        if ($index -lt 0 -or $args[$index + 1] -ne 'target') {
            throw "Installer must build, clean and run from its staging directory"
        }
        if ($args[0] -eq 'clean' -and '--release' -notin $args) {
            throw 'Installer must keep existing packages when cleaning release builds'
        }
        if ($args[0] -in @('build', 'run') -and '--locked' -notin $args) {
            throw 'Installer must use the locked dependencies'
        }
        if ($args[0] -eq 'build') {
            New-Item -Force -ItemType Directory -Path 'target/release' | Out-Null
            Set-Content -LiteralPath 'target/release/recast.exe' -Value $buildContents
        }
        $global:LASTEXITCODE = 0
    }
    Push-Location -LiteralPath $caller
    try {
        & $script -Target deploy -Prefix 'relative prefix'
        & $script -Target run -Prefix 'relative prefix'
        if ((Get-Location).Path -ne $caller) { throw "Installer changed caller location" }
        if ((Get-Content -LiteralPath 'relative prefix/recast.exe') -ne 'fixture') {
            throw "Installer did not preserve caller-relative prefix"
        }
        $failCopy = $true
        $failed = $false
        try {
            & $script -Target install -Prefix 'relative prefix'
        } catch {
            if ($_.Exception.Message -ne 'fixture copy interrupted') { throw }
            $failed = $true
        }
        if (!$failed -or (Get-Content -LiteralPath 'relative prefix/recast.exe') -ne 'fixture') {
            throw 'Failed copy damaged the installed executable'
        }
        if ((Get-ChildItem -LiteralPath 'relative prefix' -Force).Count -ne 1) {
            throw 'Failed copy left a staged file behind'
        }
        $failCopy = $false
        $buildContents = 'updated fixture'
        & $script -Target install -Prefix 'relative prefix'
        if ((Get-Content -LiteralPath 'relative prefix/recast.exe') -ne $buildContents -or
            (Get-ChildItem -LiteralPath 'relative prefix' -Force).Count -ne 1) {
            throw 'Successful upgrade did not replace the executable and clean the staging files'
        }
    } finally {
        Pop-Location
    }
} finally {
    Remove-Item -LiteralPath $fixture -Recurse -Force
}
