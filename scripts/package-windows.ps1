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

& (Join-Path $PSScriptRoot "prepare-windows-binaries.ps1") -StageDir $StageDir

Copy-Item (Join-Path $RepoRoot "LICENSE") (Join-Path $StageDir "LICENSE")
Copy-Item (Join-Path $RepoRoot "NOTICE") (Join-Path $StageDir "NOTICE")
Copy-Item (Join-Path $RepoRoot "docs\THIRD_PARTY_LICENSES.md") (Join-Path $StageDir "THIRD_PARTY_LICENSES.md")

$Python = if (Get-Command python -ErrorAction SilentlyContinue) { "python" } else { "python3" }
& $Python (Join-Path $RepoRoot "scripts\generate-third-party-notices.py") `
    --manifest-path (Join-Path $RepoRoot "Cargo.toml") `
    --strict-host `
    --out (Join-Path $StageDir "THIRD_PARTY_NOTICES.txt")
if ($LASTEXITCODE -ne 0) {
    throw "Failed to generate THIRD_PARTY_NOTICES.txt"
}

& $Python (Join-Path $RepoRoot "scripts\generate_sbom.py") --out (Join-Path $StageDir "sbom.cdx.json")
if ($LASTEXITCODE -ne 0) { throw "Failed to generate the CycloneDX SBOM." }

$ReadmeText = @"
DoTools v${Version} (Windows ${Arch} Portable)
==============================================

Pure-Rust, zero-server, local-first desktop launcher & local MCP host.

Quick Start:
1. Extract this ZIP to any local folder (keep dotools.exe and dotools-plugin-worker.exe together).
2. Double-click dotools.exe or run .\dotools.exe in PowerShell.
   - Default global hotkey: Alt+Space (press Esc or Alt+Space to hide; click tray icon to reopen).
   - Headless background host: .\dotools.exe --headless
   - Diagnostics: .\dotools.exe diag

Local MCP (Codex ~/.codex/config.toml):
  [mcp_servers.dotools]
  command = "C:\\path\\to\\dotools.exe"
  args = ["mcp", "--client-name", "codex", "--auto-wake"]

Documentation, source code, and issue tracker:
  https://github.com/liangmang-ai/dotools

License & Third-Party Notices:
  See LICENSE, NOTICE, THIRD_PARTY_LICENSES.md, and THIRD_PARTY_NOTICES.txt in this folder.
"@
Set-Content -Path (Join-Path $StageDir "README.txt") -Value $ReadmeText -Encoding utf8

& $Python (Join-Path $PSScriptRoot "smoke-package.py") (Join-Path $StageDir "dotools.exe")
if ($LASTEXITCODE -ne 0) { throw "Staged package smoke test failed." }
$ZipPath = Join-Path $OutDir "dotools-${Version}-windows-${Arch}.zip"
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
Compress-Archive -Path "$StageDir\*" -DestinationPath $ZipPath -CompressionLevel Optimal

$Hash = (Get-FileHash -Algorithm SHA256 $ZipPath).Hash.ToLower()
"$Hash  $(Split-Path -Leaf $ZipPath)`n" | Set-Content -Encoding ascii -NoNewline -LiteralPath "${ZipPath}.sha256"
$ZipBytes = (Get-Item $ZipPath).Length
$StageBytes = (Get-ChildItem -Recurse -File $StageDir | Measure-Object -Property Length -Sum).Sum
Write-Host ("Packaged: {0} ({1:N2} MiB / {2} bytes)" -f $ZipPath, ($ZipBytes / 1MB), $ZipBytes)
Write-Host ("Unpacked: {0:N2} MiB ({1} bytes)" -f ($StageBytes / 1MB), $StageBytes)
Write-Host "SHA-256:  $Hash"
