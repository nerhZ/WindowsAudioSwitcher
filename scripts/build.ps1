# Builds the release binary, NSIS installer, and updater signature locally.
# Reads the minisign private key from ~/.tauri/audioswitch.key so you don't
# have to set env vars manually.
$ErrorActionPreference = "Stop"

$cargoToml = Get-Content "Cargo.toml" -Raw
if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    Write-Error "Could not read version from Cargo.toml"
}
$version = $Matches[1]

Write-Host "Building release binary (v$version)..."
cargo build --release
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

New-Item -ItemType Directory -Force "dist-installer" | Out-Null

$makensis = Get-Command makensis -ErrorAction SilentlyContinue
if (-not $makensis) {
    $defaultNsis = "C:\Program Files (x86)\NSIS\makensis.exe"
    if (Test-Path $defaultNsis) {
        $makensis = Get-Command $defaultNsis
    } else {
        Write-Error "NSIS (makensis) not found. Install NSIS or add it to PATH."
    }
}

Write-Host "Packaging NSIS installer..."
& $makensis.Source "-DVERSION=$version" "installer\installer.nsi"
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$installer = "dist-installer\Windows-Audio-Switcher_${version}_x64-setup.exe"
$keyPath = Join-Path $HOME ".tauri\audioswitch.key"
if (Test-Path $keyPath) {
    $env:TAURI_SIGNING_PRIVATE_KEY = (Get-Content $keyPath -Raw).Trim()
    if (-not $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD) {
        Read-Host -Prompt "Signing key password" -AsSecureString |
            ConvertFrom-SecureString -AsPlainText |
            ForEach-Object { $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = $_ }
    }
    Write-Host "Signing installer..."
    cargo run --quiet --manifest-path tools/signer/Cargo.toml -- $installer
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
} else {
    Write-Warning "No signing key at $keyPath - built unsigned installer at $installer"
}

Write-Host "Done: $installer"
