#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$Path
)

$ErrorActionPreference = 'Stop'

# Parameter default expressions are evaluated before script-scope automatic
# variables are reliably available. Resolve the sibling target after param().
$scriptDirectory = $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($scriptDirectory)) {
    $invokedScript = $MyInvocation.MyCommand.Path
    if (-not [string]::IsNullOrWhiteSpace($invokedScript)) {
        $scriptDirectory = Split-Path -Parent $invokedScript
    }
}
if ([string]::IsNullOrWhiteSpace($scriptDirectory)) {
    $scriptDirectory = (Get-Location).Path
}

if ([string]::IsNullOrWhiteSpace($Path)) {
    $Path = Join-Path -Path $scriptDirectory -ChildPath 'Update-CRAI.ps1'
}
elseif (-not [System.IO.Path]::IsPathRooted($Path)) {
    $Path = Join-Path -Path $scriptDirectory -ChildPath $Path
}

try {
    $resolvedPath = (Resolve-Path -LiteralPath $Path -ErrorAction Stop).Path
}
catch {
    Write-Host ("[SYNTAX-FAIL] Script not found: {0}" -f $Path) -ForegroundColor Red
    exit 2
}

$tokens = $null
$parseErrors = $null
[void][System.Management.Automation.Language.Parser]::ParseFile(
    $resolvedPath,
    [ref]$tokens,
    [ref]$parseErrors
)

if ($parseErrors.Count -gt 0) {
    Write-Host ("[SYNTAX-FAIL] {0} parser error(s) in {1}" -f $parseErrors.Count, $resolvedPath) -ForegroundColor Red
    foreach ($parseError in $parseErrors) {
        $line = $parseError.Extent.StartLineNumber
        $column = $parseError.Extent.StartColumnNumber
        Write-Host ("Line {0}, Column {1}: {2}" -f $line, $column, $parseError.Message) -ForegroundColor Red
        Write-Host $parseError.Extent.Text
    }
    exit 1
}

Write-Host ("[SYNTAX-PASS] Windows PowerShell {0}; {1}" -f $PSVersionTable.PSVersion, $resolvedPath) -ForegroundColor Green
exit 0
