#requires -Version 7.3
[CmdletBinding()]
param([string]$EvidencePath = '', [string]$ToolsDirectory = '')
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$project = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if (-not $ToolsDirectory) { $ToolsDirectory = Join-Path $project '.tools' }
$compilerDirectory = Join-Path $ToolsDirectory 'llvm-mingw-20261006-ucrt-x86_64\bin'
$compiler = Join-Path $compilerDirectory 'clang.exe'
$resourceCompiler = Join-Path $compilerDirectory 'windres.exe'
$gate = Join-Path $PSScriptRoot 'assert-release-file-version.ps1'
$fixture = Join-Path ([IO.Path]::GetTempPath()) ('VineMix.FileVersion.Tests-' + [Guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $fixture
$checks = [Collections.Generic.List[string]]::new()
$previousPath = $env:PATH
try {
    $env:PATH = $compilerDirectory + ';' + $previousPath
    $version = '1.2.3-beta.4'; $numeric = '1.2.3.5'
    # The version resource tools\winres.rs compiles into every Rust executable,
    # with this test's versions. Keep the two layouts in step.
    $resource = @"
1 VERSIONINFO
 FILEVERSION 1,2,3,5
 PRODUCTVERSION 1,2,3,5
 FILEFLAGSMASK 0x3f
 FILEFLAGS 0x2
 FILEOS 0x40004
 FILETYPE 0x1
 FILESUBTYPE 0x0
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "040904b0"
  BEGIN
   VALUE "CompanyName", "VineMix\0"
   VALUE "FileDescription", "VineMix file-version fixture\0"
   VALUE "FileVersion", "$numeric\0"
   VALUE "InternalName", "fixture\0"
   VALUE "OriginalFilename", "fixture.exe\0"
   VALUE "ProductName", "VineMix\0"
   VALUE "ProductVersion", "$version\0"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x409, 1200
 END
END
"@
    $main = Join-Path $fixture 'inert.c'
    [IO.File]::WriteAllText($main, 'int main(void) { return 0; }')
    function Build-Fixture([string]$name, [string]$text) {
        $rc = Join-Path $fixture ($name + '.rc'); $object = Join-Path $fixture ($name + '.o'); $exe = Join-Path $fixture ($name + '.exe')
        [IO.File]::WriteAllText($rc, $text)
        & $resourceCompiler $rc -O coff -o $object
        if ($LASTEXITCODE) { throw 'Synthetic Windows version resource compilation failed.' }
        & $compiler $main $object -o $exe
        if ($LASTEXITCODE) { throw 'Synthetic inert executable compilation failed.' }
        return $exe
    }
    function Reject-Fixture([string]$path, [string]$description) {
        $rejected = $false
        try { & $gate -Path $path -Version $version -NumericVersion $numeric }
        catch { $rejected = $_.Exception.Message.StartsWith('Release version metadata mismatch', [StringComparison]::Ordinal) }
        if (-not $rejected) { throw $description }
        $checks.Add($description)
    }
    $valid = Build-Fixture 'current-template' $resource
    & $gate -Path $valid -Version $version -NumericVersion $numeric
    $legacyParsed = $null
    if (-not [Version]::TryParse([Diagnostics.FileVersionInfo]::GetVersionInfo($valid).FileVersion, [ref]$legacyParsed) -or $legacyParsed -ne [Version]$numeric) {
        throw 'The resource layout must also pass the numeric string comparison used by released updaters.'
    }
    $checks.Add('The Rust executables'' resource layout produces numeric FileVersion text and fixed fields accepted by released updaters, while ProductVersion retains semver.')
    $legacy = Build-Fixture 'legacy-semver-fileversion' ($resource.Replace('"FileVersion", "' + $numeric + '\0"', '"FileVersion", "' + $version + '\0"'))
    Reject-Fixture $legacy 'A legacy semver FileVersion string is rejected even when its fixed numeric resource is correct.'
    $wrongText = Build-Fixture 'wrong-fileversion-text' ($resource.Replace('"FileVersion", "' + $numeric + '\0"', '"FileVersion", "1.2.3.9\0"'))
    Reject-Fixture $wrongText 'Incorrect numeric FileVersion text is rejected independently of correct fixed fields.'
    $wrongFixed = Build-Fixture 'wrong-fileversion-fixed' ($resource.Replace(' FILEVERSION 1,2,3,5', ' FILEVERSION 1,2,3,9'))
    Reject-Fixture $wrongFixed 'Incorrect fixed FileVersion fields are rejected independently of correct numeric text.'
    $wrongProduct = Build-Fixture 'wrong-productversion' ($resource.Replace('"ProductVersion", "' + $version + '\0"', '"ProductVersion", "1.2.3-beta.9\0"'))
    Reject-Fixture $wrongProduct 'A mismatched ProductVersion is rejected even when both FileVersion representations agree.'
    $result = [ordered]@{passed=$true;checks=$checks.Count;scope='Compiled inert PE fixtures only. Executables were inspected, never launched. No app, engine, installation, personal settings or release assets were changed.';results=@($checks)}
    if ($EvidencePath) { $result | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $EvidencePath -Encoding utf8 }
    Write-Output ('PASS: ' + $checks.Count + ' release file-version checks; inert PE metadata only.')
} finally {
    $env:PATH = $previousPath
    $resolved = [IO.Path]::GetFullPath($fixture)
    if ([IO.Path]::GetDirectoryName($resolved).TrimEnd('\') -ne [IO.Path]::GetTempPath().TrimEnd('\') -or [IO.Path]::GetFileName($resolved) -notlike 'VineMix.FileVersion.Tests-*') {
        throw 'Fixture cleanup escaped its named temporary root.'
    }
    Remove-Item -LiteralPath $resolved -Recurse -Force
}
$global:LASTEXITCODE = 0
