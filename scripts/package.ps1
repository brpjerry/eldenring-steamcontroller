#Requires -Version 5.1
<#
.SYNOPSIS
    Packages the built er_steamcontroller.dll into a release zip.

.DESCRIPTION
    Expects `cargo build --release --target <Target> -p er-steamcontroller-mod`
    to have run already. Checks that the DLL is a 64-bit PE DLL, then writes
    <OutDir>/er-steamcontroller-<version>[-g<sha7>]-windows-x64.zip with one
    top-level `er-steamcontroller/` folder, ready to extract into an ME3
    profile's mods directory. Entry timestamps come from the commit time so
    the zip only changes when its contents do.

    Works on Windows PowerShell 5.1 and PowerShell 7.

.PARAMETER Version
    Release version (from release preflight). Must equal the Cargo workspace
    version. Defaults to the Cargo workspace version.

.PARAMETER Snapshot
    Append the short commit SHA to the zip name (CI builds that are not releases).
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$OutDir = 'dist',
    [string]$Target = 'x86_64-pc-windows-msvc',
    [switch]$Snapshot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Invoke-Native {
    param([string]$Exe, [string[]]$Arguments)
    $output = & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Exe $($Arguments -join ' ') failed with exit code $LASTEXITCODE" }
    return $output
}

$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $metadata = (Invoke-Native cargo @('metadata', '--no-deps', '--format-version', '1', '--locked')) -join "`n" | ConvertFrom-Json
    $manifestVersion = ($metadata.packages | Where-Object { $_.name -eq 'er-steamcontroller-mod' }).version
    if (-not $manifestVersion) { throw 'er-steamcontroller-mod not found in cargo metadata' }
    if (-not $Version) {
        $Version = $manifestVersion
    } elseif ($Version -ne $manifestVersion) {
        throw "Requested version '$Version' does not match Cargo workspace version '$manifestVersion'"
    }

    $commit = ((Invoke-Native git @('rev-parse', 'HEAD')) | Select-Object -First 1).Trim()
    $commitTime = [DateTimeOffset]::Parse(((Invoke-Native git @('show', '-s', '--format=%cI', 'HEAD')) | Select-Object -First 1).Trim())

    $name = "er-steamcontroller-$Version"
    if ($Snapshot) { $name += "-g$($commit.Substring(0, 7))" }
    $name += '-windows-x64'

    $dll = Join-Path $root "target/$Target/release/er_steamcontroller.dll"
    if (-not (Test-Path -LiteralPath $dll -PathType Leaf)) {
        throw "Missing $dll; run: cargo build --release --locked --target $Target -p er-steamcontroller-mod"
    }

    # Must be a PE image (MZ, PE\0\0), AMD64, with IMAGE_FILE_DLL set.
    $bytes = [IO.File]::ReadAllBytes($dll)
    if ($bytes.Length -lt 0x40 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) { throw "$dll is not a PE image" }
    $pe = [BitConverter]::ToInt32($bytes, 0x3C)
    if ($pe -lt 0 -or $pe + 24 -gt $bytes.Length -or [BitConverter]::ToUInt32($bytes, $pe) -ne 0x00004550) { throw "$dll has no PE header" }
    $machine = [BitConverter]::ToUInt16($bytes, $pe + 4)
    $characteristics = [BitConverter]::ToUInt16($bytes, $pe + 22)
    if ($machine -ne 0x8664) { throw ('{0} targets machine 0x{1:X4}, expected AMD64 (0x8664)' -f $dll, $machine) }
    if (($characteristics -band 0x2000) -eq 0) { throw "$dll is not a DLL" }

    $outPath = if ([IO.Path]::IsPathRooted($OutDir)) { $OutDir } else { Join-Path $root $OutDir }
    New-Item -ItemType Directory -Force -Path $outPath | Out-Null
    $zip = Join-Path $outPath "$name.zip"
    if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }

    # Entry name -> content bytes, in archive order.
    $entries = [ordered]@{
        'er_steamcontroller.dll'  = $bytes
        'README.md'               = [IO.File]::ReadAllBytes((Join-Path $root 'README.md'))
        'LICENSE'                 = [IO.File]::ReadAllBytes((Join-Path $root 'LICENSE'))
        'LICENSE-EXCEPTION'       = [IO.File]::ReadAllBytes((Join-Path $root 'LICENSE-EXCEPTION'))
        'THIRD_PARTY_NOTICES.md'  = [IO.File]::ReadAllBytes((Join-Path $root 'THIRD_PARTY_NOTICES.md'))
        'source-revision'         = [Text.Encoding]::ASCII.GetBytes("$commit`n")
    }

    # ZipArchive directly (not Compress-Archive) so entry names always use '/'
    # and timestamps are fixed.
    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    $stream = [IO.File]::Open($zip, [IO.FileMode]::CreateNew)
    try {
        $archive = New-Object IO.Compression.ZipArchive($stream, [IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($entryName in $entries.Keys) {
                $entry = $archive.CreateEntry("er-steamcontroller/$entryName", [IO.Compression.CompressionLevel]::Optimal)
                $entry.LastWriteTime = $commitTime
                $entryStream = $entry.Open()
                try {
                    $data = [byte[]]$entries[$entryName]
                    $entryStream.Write($data, 0, $data.Length)
                } finally {
                    $entryStream.Dispose()
                }
            }
        } finally {
            $archive.Dispose()
        }
    } finally {
        $stream.Dispose()
    }

    # Read it back and check the entry list.
    $check = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $actual = @($check.Entries | ForEach-Object { $_.FullName })
    } finally {
        $check.Dispose()
    }
    $expected = @($entries.Keys | ForEach-Object { "er-steamcontroller/$_" })
    if (Compare-Object $expected $actual) { throw "Unexpected zip contents: $($actual -join ', ')" }

    Write-Host "Packaged $zip"
    $actual | ForEach-Object { Write-Host "  $_" }
    if ($env:GITHUB_OUTPUT) {
        Add-Content -LiteralPath $env:GITHUB_OUTPUT -Value "zip=$zip" -Encoding utf8
        Add-Content -LiteralPath $env:GITHUB_OUTPUT -Value "name=$name" -Encoding utf8
    }
} finally {
    Pop-Location
}
