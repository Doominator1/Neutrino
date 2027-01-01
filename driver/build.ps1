# Builds and signs the display driver into target\release\NeutrinoVDD, where
# neutrino.exe looks for it when it installs itself.
#
# Needs Visual Studio with C++, the Windows SDK, and the WDK's NuGet package
# (Microsoft.Windows.WDK.x64) unpacked at $Wdk.
#
# The certificate is made for this one build, and its private key is deleted
# as soon as the driver is signed: nothing else can ever be signed with it.
param([Parameter(Mandatory)][string]$Wdk)
$ErrorActionPreference = 'Stop'

$root = Split-Path $PSScriptRoot
$out = "$root\target\release\NeutrinoVDD"
$obj = "$root\target\NeutrinoVDD"
Remove-Item $out, $obj -Recurse -Force -ErrorAction Ignore
New-Item $out, $obj -ItemType Directory -Force | Out-Null

function Find($under, $pattern) {
    $f = Get-ChildItem $under -Recurse -File -ErrorAction Ignore | Where-Object FullName -like $pattern |
        Sort-Object FullName | Select-Object -Last 1
    if (!$f) { throw "no $pattern under $under" }
    $f.FullName
}
$kits = "${env:ProgramFiles(x86)}\Windows Kits\10"
$wdf = Split-Path (Find "$Wdk\c\Include" '*\wdf\umdf\2.25\wdf.h')
$wdfLib = Find "$Wdk\c\Lib" '*\wdf\umdf\x64\2.25\WdfDriverStubUm.lib'
$idd = Split-Path (Find "$Wdk\c\Include" '*\um\iddcx\1.9\IddCx.h')
$iddLib = Find "$Wdk\c\Lib" '*\um\x64\iddcx\1.9\IddCxStub.lib'
$inf2cat = Find "$Wdk\c\bin" '*\Inf2Cat.exe'
$signtool = Find "$kits\bin" '*\x64\signtool.exe'

$vs = & "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -property installationPath
$cl = "cl /nologo /c /O2 /MT /EHsc /std:c++17 /W4 /WX /guard:cf /DUNICODE /D_UNICODE /DNTDDI_VERSION=0x0A000010 " +
    "/DUMDF_VERSION_MAJOR=2 /DUMDF_VERSION_MINOR=25 /DIDDCX_VERSION_MAJOR=1 /DIDDCX_VERSION_MINOR=9 /DIDDCX_MINIMUM_VERSION_REQUIRED=4 " +
    "/external:W0 /external:I `"$wdf`" /external:I `"$idd`" /Fo`"$obj\NeutrinoVDD.obj`" `"$PSScriptRoot\NeutrinoVDD.cpp`""
$link = "link /nologo /DLL /OPT:REF /OPT:ICF /guard:cf /OUT:`"$out\NeutrinoVDD.dll`" /IMPLIB:`"$obj\NeutrinoVDD.lib`" `"$obj\NeutrinoVDD.obj`" " +
    "`"$wdfLib`" `"$iddLib`" OneCoreUAP.lib ntdll.lib d3d11.lib dxgi.lib avrt.lib"
Set-Content "$obj\build.cmd" "@call `"$vs\VC\Auxiliary\Build\vcvars64.bat`" >nul`r`n@$cl || exit /b 1`r`n@$link || exit /b 1"
cmd /c "$obj\build.cmd"
if ($LASTEXITCODE) { throw 'the driver did not build' }

# Windows only replaces a driver with one of another version.
$now = Get-Date
$version = '{0:MM/dd/yyyy},1.{0:yy}.{1}.{2}' -f $now, $now.DayOfYear, [int][Math]::Floor($now.TimeOfDay.TotalSeconds / 2)
(Get-Content "$PSScriptRoot\NeutrinoVDD.inf") -replace '^DriverVer = .*', "DriverVer = $version" | Set-Content "$out\NeutrinoVDD.inf"
& $inf2cat /driver:$out /os:10_X64 /uselocaltime
if ($LASTEXITCODE) { throw 'inf2cat failed' }

$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=Neutrino Virtual Display' `
    -CertStoreLocation Cert:\CurrentUser\My -KeyExportPolicy NonExportable -NotAfter (Get-Date).AddYears(20)
try {
    & $signtool sign /q /fd SHA256 /s My /sha1 $cert.Thumbprint "$out\NeutrinoVDD.cat"
    if ($LASTEXITCODE) { throw 'signing failed' }
    Export-Certificate -Cert $cert -FilePath "$out\NeutrinoVDD.cer" | Out-Null
} finally {
    Remove-Item "Cert:\CurrentUser\My\$($cert.Thumbprint)" -DeleteKey
}
"built $out"
