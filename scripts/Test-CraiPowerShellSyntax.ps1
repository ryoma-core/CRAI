[CmdletBinding()]
param([string]$RepositoryRoot = (Split-Path -Parent $PSScriptRoot))
$ErrorActionPreference = 'Stop'
$RepositoryRoot = [IO.Path]::GetFullPath($RepositoryRoot)
$files = @(Get-ChildItem -LiteralPath $RepositoryRoot -Filter '*.ps1' -File -Recurse -ErrorAction Stop |
    Where-Object { $_.FullName -notmatch '[\\/](\.git|target|node_modules|dist)[\\/]' } |
    Sort-Object FullName)
if ($files.Count -eq 0) { throw "No PowerShell scripts found under $RepositoryRoot" }
$failures = [Collections.Generic.List[object]]::new()
foreach ($file in $files) {
    $tokens = $null
    $parseErrors = $null
    [void][System.Management.Automation.Language.Parser]::ParseFile($file.FullName,[ref]$tokens,[ref]$parseErrors)
    foreach ($parseError in @($parseErrors)) {
        $failures.Add([pscustomobject]@{
            path = $file.FullName.Substring($RepositoryRoot.Length).TrimStart([char[]]@(92,47))
            line = $parseError.Extent.StartLineNumber
            column = $parseError.Extent.StartColumnNumber
            message = $parseError.Message
            error_id = $parseError.ErrorId
        })
    }
}
if ($failures.Count -gt 0) {
    $failures | Format-Table -AutoSize | Out-String | Write-Host
    Write-Host "PowerShell syntax validation failed: $($failures.Count) parser error(s) across $($files.Count) file(s)."
    exit 2
}
Write-Host "PowerShell syntax validation passed: $($files.Count) file(s)."
