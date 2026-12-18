# Optional developer-only download. Run from the repository root.
$ErrorActionPreference = 'Stop'
$base = 'https://huggingface.co/Xenova/all-MiniLM-L6-v2/resolve/751bff37182d3f1213fa05d7196b954e230abad9'
$dir = New-Item -ItemType Directory -Path target/probes -Force
function Get-ProbeFile($remote, $local, $size, $digest) {
    $path = Join-Path $dir.FullName $local
    if (!(Test-Path -LiteralPath $path)) {
        $tmp = "$path.part"
        curl.exe -fsSL --proto '=https' --proto-redir '=https' "$base/$remote" -o $tmp
        if ($LASTEXITCODE -ne 0) { throw "Download failed for $local" }
    } else {
        $tmp = $path
    }
    if ((Get-Item -LiteralPath $tmp).Length -ne $size -or (Get-FileHash -LiteralPath $tmp).Hash -ne $digest) {
        throw "Verification failed for $local"
    }
    if ($tmp -ne $path) { Move-Item -LiteralPath $tmp -Destination $path }
    "Verified $local ($size bytes)"
}
Get-ProbeFile 'onnx/model_quantized.onnx' 'model.onnx' 22972370 'AFDB6F1A0E45B715D0BB9B11772F032C399BABD23BFC31FED1C170AFC848BDB1'
Get-ProbeFile 'tokenizer.json' 'tokenizer.json' 711661 'DA0E79933B9ED51798A3AE27893D3C5FA4A201126CEF75586296DF9B4D2C62A0'
