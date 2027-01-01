param(
    [string]$OutDir = "dist",
    [string]$Arch = "x64"
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
$CargoToml = Get-Content (Join-Path $RepoRoot "Cargo.toml")
$VersionLine = ($CargoToml | Select-String '^version = "([^"]+)"' | Select-Object -First 1)
$Version = $VersionLine.Matches[0].Groups[1].Value

$BinMain = Join-Path $RepoRoot "target\release\dotools.exe"
$BinWorker = Join-Path $RepoRoot "target\release\dotools-plugin-worker.exe"

if (-not (Test-Path $BinMain) -or -not (Test-Path $BinWorker)) {
    throw "Release binaries not found. Run 'cargo build --release --locked' first."
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$StageDir = Join-Path $OutDir "dotools-${Version}-windows-${Arch}"
if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
New-Item -ItemType Directory -Force -Path $StageDir | Out-Null

Copy-Item $BinMain (Join-Path $StageDir "dotools.exe")
Copy-Item $BinWorker (Join-Path $StageDir "dotools-plugin-worker.exe")
Copy-Item (Join-Path $RepoRoot "LICENSE") (Join-Path $StageDir "LICENSE")
Copy-Item (Join-Path $RepoRoot "NOTICE") (Join-Path $StageDir "NOTICE")
Copy-Item (Join-Path $RepoRoot "README.md") (Join-Path $StageDir "README.md")

$ZipPath = Join-Path $OutDir "dotools-${Version}-windows-${Arch}.zip"
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
Compress-Archive -Path "$StageDir\*" -DestinationPath $ZipPath -CompressionLevel Optimal

$Hash = (Get-FileHash -Algorithm SHA256 $ZipPath).Hash.ToLower()
"$Hash  $(Split-Path -Leaf $ZipPath)" | Out-File -Encoding ascii "${ZipPath}.sha256"
$ZipBytes = (Get-Item $ZipPath).Length
$StageBytes = (Get-ChildItem -Recurse -File $StageDir | Measure-Object -Property Length -Sum).Sum
Write-Host ("Packaged: {0} ({1:N2} MiB / {2} bytes)" -f $ZipPath, ($ZipBytes / 1MB), $ZipBytes)
Write-Host ("Unpacked: {0:N2} MiB ({1} bytes)" -f ($StageBytes / 1MB), $StageBytes)
Write-Host "SHA-256:  $Hash"
