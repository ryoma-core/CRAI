[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })]
    [string]$Path,
    [string]$OutputPath = "",
    [ValidateRange(1, 256)]
    [int]$MaxMiB = 64
)

$ErrorActionPreference = "Stop"
$resolved = (Resolve-Path -LiteralPath $Path).Path
$info = Get-Item -LiteralPath $resolved
if ($info.Length -gt ($MaxMiB * 1MB)) {
    throw "File is $($info.Length) bytes, above the diagnostic limit of $MaxMiB MiB. Increase -MaxMiB deliberately if needed."
}

[byte[]]$bytes = [IO.File]::ReadAllBytes($resolved)
$sha256 = (Get-FileHash -LiteralPath $resolved -Algorithm SHA256).Hash
$encoding = "unknown"
$bom = "none"
$offset = $null
$errorKind = $null
$errorLength = $null
$utf8Valid = $false
$payload = $bytes

if ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF) {
    $encoding = "utf-8"
    $bom = "utf-8"
    $payload = New-Object byte[] ($bytes.Length - 3)
    [Array]::Copy($bytes, 3, $payload, 0, $payload.Length)
    $baseOffset = 3
    $decoder = [System.Text.UTF8Encoding]::new($false, $true)
} elseif ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFF -and $bytes[1] -eq 0xFE) {
    $encoding = "utf-16le"
    $bom = "utf-16le"
    $payload = New-Object byte[] ($bytes.Length - 2)
    [Array]::Copy($bytes, 2, $payload, 0, $payload.Length)
    $baseOffset = 2
    $decoder = [System.Text.UnicodeEncoding]::new($false, $false, $true)
} elseif ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFE -and $bytes[1] -eq 0xFF) {
    $encoding = "utf-16be"
    $bom = "utf-16be"
    $payload = New-Object byte[] ($bytes.Length - 2)
    [Array]::Copy($bytes, 2, $payload, 0, $payload.Length)
    $baseOffset = 2
    $decoder = [System.Text.UnicodeEncoding]::new($true, $false, $true)
} else {
    $baseOffset = 0
    $decoder = [System.Text.UTF8Encoding]::new($false, $true)
}

if ($encoding -like "utf-16*" -and ($payload.Length % 2 -ne 0)) {
    $offset = $bytes.Length - 1
    $errorKind = "IncompleteUtf16CodeUnit"
    $errorLength = 1
} else {
    try {
        $null = $decoder.GetString($payload)
        $utf8Valid = $true
        if ($encoding -eq "unknown") { $encoding = "utf-8-no-bom" }
    } catch [System.Text.DecoderFallbackException] {
        $encoding = if ($bom -eq "none") { "invalid-utf8-or-legacy-codepage" } else { $encoding }
        $offset = $baseOffset + [Math]::Max(0, $_.Exception.Index)
        $errorKind = $_.Exception.GetType().Name
        $errorLength = 1
    }
}

$zeroEven = 0
$zeroOdd = 0
for ($i = 0; $i -lt $bytes.Length; $i++) {
    if ($bytes[$i] -eq 0) {
        if (($i % 2) -eq 0) { $zeroEven++ } else { $zeroOdd++ }
    }
}
$evenCount = [Math]::Ceiling($bytes.Length / 2.0)
$oddCount = [Math]::Floor($bytes.Length / 2.0)
$evenRatio = if ($evenCount -gt 0) { $zeroEven / $evenCount } else { 0 }
$oddRatio = if ($oddCount -gt 0) { $zeroOdd / $oddCount } else { 0 }
$heuristic = "none"
if ($bom -eq "none" -and -not $utf8Valid) {
    if ($oddRatio -gt 0.25 -and $evenRatio -lt 0.10) { $heuristic = "possible-utf16le-without-bom" }
    elseif ($evenRatio -gt 0.25 -and $oddRatio -lt 0.10) { $heuristic = "possible-utf16be-without-bom" }
}

$report = [pscustomobject]@{
    path = $resolved
    extension = $info.Extension
    size_bytes = $info.Length
    last_write_time_utc = $info.LastWriteTimeUtc.ToString("o")
    sha256 = $sha256
    bom = $bom
    encoding_result = $encoding
    strict_decode_succeeded = $utf8Valid
    first_invalid_byte_offset = $offset
    decoder_error_kind = $errorKind
    decoder_error_length = $errorLength
    zero_byte_count = $zeroEven + $zeroOdd
    zero_byte_even_offset_ratio = [Math]::Round($evenRatio, 4)
    zero_byte_odd_offset_ratio = [Math]::Round($oddRatio, 4)
    no_bom_heuristic = $heuristic
    legacy_code_page_guessed = $false
    raw_content_included = $false
}
$json = $report | ConvertTo-Json -Depth 5
if (-not [string]::IsNullOrWhiteSpace($OutputPath)) {
    $fullOutput = [IO.Path]::GetFullPath($OutputPath)
    $directory = Split-Path -Parent $fullOutput
    if ($directory) { New-Item -ItemType Directory -Force -Path $directory | Out-Null }
    [IO.File]::WriteAllText($fullOutput, $json, [System.Text.UTF8Encoding]::new($false))
    Write-Host "Encoding diagnostic written to $fullOutput"
}
$json
