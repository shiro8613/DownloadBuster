# PowerShell 7, from the repository root
param([switch]$Versioned)
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot
$target = 'x86_64-pc-windows-msvc'
cargo build --locked --release --target $target
if ($LASTEXITCODE -ne 0) { throw 'Release build failed' }
$metadata = cargo metadata --offline --locked --format-version=1 | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'Cargo metadata failed' }
$notices = foreach ($package in $metadata.packages) {
    if (!$package.source) { continue }
    $directory = Split-Path -LiteralPath $package.manifest_path
    $licenses = Get-ChildItem -LiteralPath $directory -File | Where-Object Name -Match '^LICENSE(-MIT|-UNICODE)?$'
    if (!$licenses) { throw "Review license for $($package.name)" }
    "===== $($package.name) $($package.version) ====="
    foreach ($license in $licenses) { Get-Content -LiteralPath $license.FullName -Raw -Encoding UTF8 }
}
$out = 'dist/DownloadBuster'
if ($Versioned) {
    $version = ($metadata.packages | Where-Object name -EQ 'download-buster').version
    $out = "dist/DownloadBuster-$version"
}
New-Item -ItemType Directory -Force -Path $out | Out-Null
$exe = "target/$target/release/download-buster.exe"
Copy-Item -LiteralPath $exe -Destination "$out/DownloadBuster.exe"
Copy-Item -LiteralPath 'README.md','docs/validation.md','config.example.toml','assets/fonts/OFL.txt' -Destination $out
$notices | Set-Content -LiteralPath "$out/THIRD-PARTY.txt" -Encoding utf8
$files = 'DownloadBuster.exe','OFL.txt','THIRD-PARTY.txt','README.md','config.example.toml','validation.md'
$paths = foreach ($file in $files) { Join-Path $out $file }
$zip = 'dist/DownloadBuster-win-x64.zip'
Compress-Archive -LiteralPath $paths -DestinationPath $zip -Force
$archive = [IO.Compression.ZipFile]::OpenRead((Resolve-Path $zip).Path)
try {
    if ($archive.Entries.Count -ne $files.Count) { throw 'Unexpected entry count' }
    foreach ($name in $files) {
        $entry = $archive.GetEntry($name)
        if (!$entry -or !$entry.Length) { throw "Missing or empty entry $name" }
        $stream = $entry.Open()
        try {
            $reference = if ($name -eq 'DownloadBuster.exe') { $exe } else { Join-Path $out $name }
            if ((Get-FileHash -InputStream $stream).Hash -ne (Get-FileHash -LiteralPath $reference).Hash) {
                throw "Archive mismatch for $name"
            }
        } finally { $stream.Dispose() }
        Write-Output "OK  $name  $($entry.Length) bytes"
    }
} finally { $archive.Dispose() }
Get-Item -LiteralPath $zip | Select-Object FullName, Length
