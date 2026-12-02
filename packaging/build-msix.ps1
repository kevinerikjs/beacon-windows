<#
.SYNOPSIS
  Builds Beacon for Windows as Microsoft Store packages: one .msix per architecture and a
  .msixbundle with all of them, in packaging\out.

.DESCRIPTION
  Runs on Windows from the repo root or anywhere: cargo builds beacon.exe for each
  architecture (release, no test features), lays out beacon.exe, WebView2Loader.dll, the logos
  and AppxManifest.xml, and packs them with makeappx. makeappx and signtool come from an
  installed Windows SDK, or else from Microsoft's Microsoft.Windows.SDK.BuildTools NuGet
  package, which the script downloads once into packaging\.tools.

  For Partner Center, upload the .msixbundle unsigned: the Store signs it. The identity values
  must be the ones Partner Center shows (Product management, Product identity).

  -TestSign signs the packages with a self-signed certificate whose subject is -Publisher, for
  installing on a test PC. Installing it needs the certificate trusted there once
  (-TrustTestCert does that, as an administrator).

.EXAMPLE
  .\packaging\build-msix.ps1 -TestSign -TrustTestCert
  .\packaging\build-msix.ps1 -IdentityName 12345Iliaster.Beacon -Publisher "CN=ABCD-1234" -PublisherDisplayName "Iliaster" -DisplayName "Beacon for Beam"
#>
param(
  [string[]]$Arch = @("x64", "arm64"),
  [string]$Version = "",
  # Partner Center, Product identity: Package/Identity/Name.
  [string]$IdentityName = "Iliaster.BeaconForWindows",
  # Partner Center, Product identity: Package/Identity/Publisher.
  [string]$Publisher = "CN=Iliaster Test",
  # Partner Center, Product identity: Package/Properties/PublisherDisplayName.
  [string]$PublisherDisplayName = "Iliaster",
  # The app name reserved in Partner Center.
  [string]$DisplayName = "Beacon",
  [switch]$SkipBuild,
  [switch]$NoBundle,
  [switch]$TestSign,
  [switch]$TrustTestCert
)
$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$root = Split-Path -Parent $here
$out = Join-Path $here "out"
New-Item -ItemType Directory -Force $out | Out-Null

# ---- Version: Cargo's x.y.z as x.y.z.0 (the Store wants the fourth part 0) ----
if (-not $Version) {
  $line = Select-String -Path (Join-Path $root "apps\beacon\Cargo.toml") -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
  $Version = "$($line.Matches[0].Groups[1].Value).0"
}
if ($Version -notmatch '^\d+\.\d+\.\d+\.0$') { throw "Version must look like 2.0.0.0, not $Version" }
Write-Host "Beacon $Version for $($Arch -join ', ')"

# ---- makeappx and signtool ----
function Find-SdkTool([string]$name) {
  $hostArch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x64" }
  $kits = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
  if (Test-Path $kits) {
    $found = Get-ChildItem $kits -Directory | Sort-Object Name -Descending | ForEach-Object {
      foreach ($a in @($hostArch, "x64", "x86")) { Join-Path $_.FullName "$a\$name" }
    } | Where-Object { Test-Path $_ } | Select-Object -First 1
    if ($found) { return $found }
  }
  $tools = Join-Path $here ".tools"
  $pkg = Join-Path $tools "buildtools"
  if (-not (Test-Path $pkg)) {
    New-Item -ItemType Directory -Force $tools | Out-Null
    $nupkg = Join-Path $tools "buildtools.zip"
    Write-Host "Downloading Microsoft.Windows.SDK.BuildTools (makeappx, signtool) from nuget.org"
    Invoke-WebRequest "https://www.nuget.org/api/v2/package/Microsoft.Windows.SDK.BuildTools" -OutFile $nupkg -UseBasicParsing
    Expand-Archive $nupkg $pkg -Force
    Remove-Item $nupkg
  }
  $found = Get-ChildItem (Join-Path $pkg "bin") -Directory | Sort-Object Name -Descending | ForEach-Object {
    foreach ($a in @($hostArch, "x64", "x86")) { Join-Path $_.FullName "$a\$name" }
  } | Where-Object { Test-Path $_ } | Select-Object -First 1
  if (-not $found) { throw "$name not found in the Windows SDK or Microsoft.Windows.SDK.BuildTools" }
  return $found
}
$makeappx = Find-SdkTool "makeappx.exe"
$makepri = Find-SdkTool "makepri.exe"
Write-Host "makeappx: $makeappx"

function Invoke-Tool([string]$exe, [string[]]$arguments) {
  & $exe @arguments
  if ($LASTEXITCODE -ne 0) { throw "$(Split-Path -Leaf $exe) failed ($LASTEXITCODE)" }
}

# ---- Build and lay out each architecture ----
# The Rust toolchain's ABI (msvc, or gnullvm on the lab VM) decides the target names.
$hostTriple = (& rustc -vV | Select-String '^host: (.+)$').Matches[0].Groups[1].Value
$abi = $hostTriple.Split("-")[-1]
$packages = @()
foreach ($a in $Arch) {
  $cpu = switch ($a) { "x64" { "x86_64" } "arm64" { "aarch64" } default { throw "Unknown architecture $a" } }
  $triple = "$cpu-pc-windows-$abi"
  if (-not $SkipBuild) {
    Write-Host "cargo build --release -p beacon --target $triple"
    Push-Location $root
    try {
      & cargo build --release -p beacon --target $triple
      if ($LASTEXITCODE -ne 0) { throw "cargo build failed for $triple" }
    } finally { Pop-Location }
  }
  $exe = Join-Path $root "target\$triple\release\beacon.exe"
  if (-not (Test-Path $exe)) { throw "$exe is missing" }

  $layout = Join-Path $out "layout-$a"
  if (Test-Path $layout) { Remove-Item -Recurse -Force $layout }
  New-Item -ItemType Directory -Force $layout | Out-Null
  Copy-Item $exe $layout
  # beacon.exe loads WebView2Loader.dll from its own folder: it ships inside the package.
  Copy-Item (Join-Path $root "apps\beacon\assets\webview2\$a\WebView2Loader.dll") $layout
  Copy-Item (Join-Path $root "LICENSE") (Join-Path $layout "LICENSE.txt")
  Copy-Item -Recurse (Join-Path $here "Assets") (Join-Path $layout "Assets")
  $manifest = (Get-Content -Raw (Join-Path $here "AppxManifest.xml")).
    Replace("@IDENTITY_NAME@", $IdentityName).
    Replace("@PUBLISHER@", [System.Security.SecurityElement]::Escape($Publisher)).
    Replace("@PUBLISHER_DISPLAY_NAME@", [System.Security.SecurityElement]::Escape($PublisherDisplayName)).
    Replace("@DISPLAY_NAME@", [System.Security.SecurityElement]::Escape($DisplayName)).
    Replace("@VERSION@", $Version).
    Replace("@ARCH@", $a)
  [System.IO.File]::WriteAllText((Join-Path $layout "AppxManifest.xml"), $manifest, (New-Object System.Text.UTF8Encoding $false))

  # resources.pri maps Assets\StoreLogo.png and the rest to their scale-NNN and targetsize-NN
  # files, so Windows picks the sharp one for each screen.
  $priconfig = Join-Path $out "priconfig.xml"
  Invoke-Tool $makepri @("createconfig", "/cf", $priconfig, "/dq", "en-US", "/pv", "10.0.0", "/o")
  Invoke-Tool $makepri @("new", "/pr", $layout, "/cf", $priconfig, "/mn", (Join-Path $layout "AppxManifest.xml"), "/of", (Join-Path $layout "resources.pri"), "/o")

  $msix = Join-Path $out "Beacon_$($Version)_$a.msix"
  Invoke-Tool $makeappx @("pack", "/o", "/h", "SHA256", "/d", $layout, "/p", $msix)
  $packages += $msix
}

# ---- Bundle ----
$bundle = $null
if (-not $NoBundle) {
  $bundleDir = Join-Path $out "bundle"
  if (Test-Path $bundleDir) { Remove-Item -Recurse -Force $bundleDir }
  New-Item -ItemType Directory -Force $bundleDir | Out-Null
  $packages | ForEach-Object { Copy-Item $_ $bundleDir }
  $bundle = Join-Path $out "Beacon_$Version.msixbundle"
  Invoke-Tool $makeappx @("bundle", "/o", "/bv", $Version, "/d", $bundleDir, "/p", $bundle)
  Remove-Item -Recurse -Force $bundleDir
}

# ---- Test signing (never for the Store upload) ----
if ($TestSign) {
  $signtool = Find-SdkTool "signtool.exe"
  $cert = Get-ChildItem Cert:\CurrentUser\My | Where-Object { $_.Subject -eq $Publisher -and $_.HasPrivateKey } | Select-Object -First 1
  if (-not $cert) {
    Write-Host "Making a test signing certificate for $Publisher"
    $cert = New-SelfSignedCertificate -Type Custom -Subject $Publisher -KeyUsage DigitalSignature -FriendlyName "Beacon test signing" `
      -CertStoreLocation Cert:\CurrentUser\My -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3", "2.5.29.19={text}")
  }
  $cer = Join-Path $out "beacon-test.cer"
  Export-Certificate -Cert $cert -FilePath $cer | Out-Null
  if ($TrustTestCert) {
    Import-Certificate -FilePath $cer -CertStoreLocation Cert:\LocalMachine\TrustedPeople | Out-Null
    Write-Host "Trusted $cer on this PC (LocalMachine\TrustedPeople)"
  }
  $toSign = @($packages)
  if ($bundle) { $toSign += $bundle }
  foreach ($p in $toSign) {
    Invoke-Tool $signtool @("sign", "/fd", "SHA256", "/sha1", $cert.Thumbprint, "/s", "My", $p)
  }
}

Write-Host ""
Write-Host "Packages:"
$packages | ForEach-Object { Write-Host "  $_" }
if ($bundle) { Write-Host "  $bundle" }
