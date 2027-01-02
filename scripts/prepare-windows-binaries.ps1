param([Parameter(Mandatory)][string]$StageDir)

$ErrorActionPreference = "Stop"

# Both executable targets carry the multi-resolution icon from build.rs.
# Count actual PE icon groups. ExtractAssociatedIcon can return a generic icon.
if (-not ("DoTools.PackageResources" -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
namespace DoTools {
    public static class PackageResources {
        [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
        public static extern uint ExtractIconEx(string path, int index, IntPtr large, IntPtr small, uint count);
    }
}
'@
}

$Certificate = $null
if ($env:DOTOOLS_WINDOWS_SIGNING_THUMBPRINT) {
    $Thumbprint = $env:DOTOOLS_WINDOWS_SIGNING_THUMBPRINT.Trim()
    if ($Thumbprint -notmatch '^[a-fA-F0-9]{40}$') { throw "Invalid signing certificate thumbprint" }
    $Certificate = Get-Item -LiteralPath "Cert:\CurrentUser\My\$Thumbprint" -ErrorAction Stop
} else {
    Write-Warning "No Authenticode signing certificate configured. Packaging a developer preview."
}

foreach ($Name in "dotools.exe", "dotools-plugin-worker.exe") {
    $File = (Get-Item -LiteralPath (Join-Path $StageDir $Name)).FullName
    if ($Certificate) {
        $Options = @{ FilePath = $File; Certificate = $Certificate; HashAlgorithm = "SHA256" }
        if ($env:DOTOOLS_WINDOWS_TIMESTAMP_URL) {
            $Options.TimestampServer = $env:DOTOOLS_WINDOWS_TIMESTAMP_URL
        }
        Set-AuthenticodeSignature @Options | Out-Null
        $Signature = Get-AuthenticodeSignature -LiteralPath $File
        if ($Signature.Status -ne 'Valid' -or $Signature.SignerCertificate.Thumbprint -ne $Thumbprint) {
            throw "Authenticode verification failed for $Name"
        }
    }
    $Count = [DoTools.PackageResources]::ExtractIconEx($File, -1, [IntPtr]::Zero, [IntPtr]::Zero, 0)
    if ($Count -eq 0 -or $Count -eq [uint32]::MaxValue) { throw "Missing icon in $Name" }
}
