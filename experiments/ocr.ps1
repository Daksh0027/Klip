# Windows PowerShell 5.1, run from the repository root.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime, System.Drawing
$null = [Windows.Media.Ocr.OcrEngine,Windows.Foundation,ContentType=WindowsRuntime]
$null = [Windows.Graphics.Imaging.BitmapDecoder,Windows.Foundation,ContentType=WindowsRuntime]
$null = [Windows.Storage.Streams.IRandomAccessStream,Windows.Foundation,ContentType=WindowsRuntime]
$null = [Windows.Globalization.Language,Windows.Foundation,ContentType=WindowsRuntime]
$task = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.IsGenericMethod -and $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation' + [char]96 + '1'
} | Select-Object -First 1
function Wait-Operation($operation, $type) {
    $t = $task.MakeGenericMethod($type).Invoke($null,@($operation))
    $t.GetAwaiter().GetResult()
}
$dir = New-Item -ItemType Directory -Path target/probes -Force
$file = Join-Path $dir.FullName 'synthetic.png'
$image = [Drawing.Bitmap]::new(960,150)
$graphics = [Drawing.Graphics]::FromImage($image)
$font = [Drawing.Font]::new('Segoe UI',34)
$graphics.Clear([Drawing.Color]::White)
$graphics.DrawString('Connection reset by peer 104', $font, [Drawing.Brushes]::Black, 15, 30)
$image.Save($file,[Drawing.Imaging.ImageFormat]::Png)
$graphics.Dispose()
$image.Dispose()
$font.Dispose()
$tags = [Windows.Media.Ocr.OcrEngine]::AvailableRecognizerLanguages.LanguageTag
"Installed: $tags"
$missing = 'ja-JP','fr-FR','ko-KR','de-DE','en-US' | Where-Object {
    ![Windows.Media.Ocr.OcrEngine]::IsLanguageSupported([Windows.Globalization.Language]::new($_))
} | Select-Object -First 1
if ($missing) {
    $unavailable = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage([Windows.Globalization.Language]::new($missing))
    "Missing $missing returned null: $($null -eq $unavailable)"
}
$stream = [IO.File]::OpenRead($file)
try {
    $inputStream = [System.IO.WindowsRuntimeStreamExtensions]::AsRandomAccessStream($stream)
    $decoder = Wait-Operation ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($inputStream)) ([Windows.Graphics.Imaging.BitmapDecoder])
    $pixels = Wait-Operation ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
    if (!$engine) { throw 'No installed OCR engine for the user profile.' }
    $ocr = Wait-Operation ($engine.RecognizeAsync($pixels)) ([Windows.Media.Ocr.OcrResult])
    "Unpackaged OCR: $($ocr.Text) ($($timer.ElapsedMilliseconds) ms including engine creation)"
} finally {
    $stream.Dispose()
}
