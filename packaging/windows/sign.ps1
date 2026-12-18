# Signs the files given as arguments with Azure Trusted Signing (SHA-256, with
# a timestamp). Needs these in the environment (docs/code-signing.md):
#   AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET
#   TRUSTED_SIGNING_ENDPOINT, TRUSTED_SIGNING_ACCOUNT, TRUSTED_SIGNING_PROFILE
# Only the workflow calls it, and only when those secrets exist.
param([Parameter(Mandatory, ValueFromRemainingArguments)][string[]] $Files)
$ErrorActionPreference = 'Stop'

$work = Join-Path $env:RUNNER_TEMP 'trusted-signing'
$dlib = Join-Path $work 'bin/x64/Azure.CodeSigning.Dlib.dll'
if (-not (Test-Path $dlib)) {
  New-Item -ItemType Directory -Force -Path $work | Out-Null
  $zip = Join-Path $work 'client.zip'
  Invoke-WebRequest 'https://www.nuget.org/api/v2/package/Microsoft.Trusted.Signing.Client/1.0.95' -OutFile $zip
  Expand-Archive $zip -DestinationPath $work -Force
}
# The newest x64 signtool; it also runs on the ARM runner, under emulation.
$signtool = Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe' |
  Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
$meta = Join-Path $work 'metadata.json'
@{
  Endpoint = $env:TRUSTED_SIGNING_ENDPOINT
  CodeSigningAccountName = $env:TRUSTED_SIGNING_ACCOUNT
  CertificateProfileName = $env:TRUSTED_SIGNING_PROFILE
} | ConvertTo-Json | Set-Content $meta

foreach ($f in $Files) {
  & $signtool.FullName sign /v /fd SHA256 /tr 'http://timestamp.acs.microsoft.com' /td SHA256 `
    /dlib $dlib /dmdf $meta $f
  if ($LASTEXITCODE -ne 0) { throw "signtool failed for $f" }
  & $signtool.FullName verify /pa $f
  if ($LASTEXITCODE -ne 0) { throw "signature check failed for $f" }
}
