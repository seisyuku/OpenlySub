param([Parameter(Mandatory)][string]$Destination)
$ErrorActionPreference = 'Stop'
$wheel = Join-Path $Destination 'litert-wheel.zip'
$base = 'https://files.pythonhosted.org/packages/5d/02/85c6dafb13a3f0c2a280edcc7545463b6f8f7fe42a9389fa33167e9ddf7e'
$url = "$base/ai_edge_litert-2.5.0-cp311-cp311-win_amd64.whl"
if (Test-Path -LiteralPath $wheel) { throw 'Existing wheel in staging directory' }
try {
    Invoke-WebRequest -Uri $url -OutFile $wheel
    if ((Get-FileHash $wheel).Hash -ne '9b1eb8ad3ed6d44f0753c5c66ab0fea70354303711c9640f861e5119e1d69b13') { throw 'Invalid LiteRT wheel' }
    $zip = [IO.Compression.ZipFile]::OpenRead($wheel)
    try {
        $files = @{
            'ai_edge_litert/libLiteRt.dll' = 'libLiteRt.dll'
            'ai_edge_litert-2.5.0.dist-info/licenses/LICENSE' = 'LiteRT-LICENSE.txt'
        }
        foreach ($entry in $files.Keys) {
            [IO.Compression.ZipFileExtensions]::ExtractToFile($zip.GetEntry($entry), (Join-Path $Destination $files[$entry]), $false)
        }
    } finally { $zip.Dispose() }
    if ((Get-FileHash (Join-Path $Destination 'libLiteRt.dll')).Hash -ne '9276854d68ed626d627686db67b65d3e7fef518e9a55aad51e4f5ff407d2f241') { throw 'Invalid LiteRT runtime' }
} finally {
    if (Test-Path -LiteralPath $wheel) { Remove-Item -LiteralPath $wheel }
}
