$previousPreview = $env:SLINT_LIVE_PREVIEW
Push-Location -LiteralPath $PSScriptRoot
try {
    $env:SLINT_LIVE_PREVIEW = '1'
    cargo run --offline -j 4 --features preview -- @args
    $result = $LASTEXITCODE
} finally {
    $env:SLINT_LIVE_PREVIEW = $previousPreview
    Pop-Location
}
exit $result
