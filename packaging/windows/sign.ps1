# Signs the files given as arguments (SHA-256, with a timestamp) and checks the
# result. One of these has to be in the environment (docs/code-signing.md):
#   Azure Trusted Signing:
#     AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET
#     TRUSTED_SIGNING_ENDPOINT, TRUSTED_SIGNING_ACCOUNT, TRUSTED_SIGNING_PROFILE
#   A certificate from another authority, whose key is on a token or in a cloud
#   key service that has set itself up in the Windows certificate store:
#     WINDOWS_CERT_SHA1        the thumbprint of the certificate
#     WINDOWS_TIMESTAMP_URL    the timestamp server of that authority
param([Parameter(Mandatory, ValueFromRemainingArguments)][string[]] $Files)
$ErrorActionPreference = 'Stop'

# The newest x64 signtool; it also runs on the ARM runner, under emulation.
$signtool = Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe' |
  Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1

if ($env:WINDOWS_CERT_SHA1) {
  if (-not $env:WINDOWS_TIMESTAMP_URL) { throw 'WINDOWS_TIMESTAMP_URL is missing' }
  $with = @('/tr', $env:WINDOWS_TIMESTAMP_URL, '/sha1', $env:WINDOWS_CERT_SHA1)
} else {
  $work = Join-Path $env:RUNNER_TEMP 'trusted-signing'
  $dlib = Join-Path $work 'bin/x64/Azure.CodeSigning.Dlib.dll'
  if (-not (Test-Path $dlib)) {
    New-Item -ItemType Directory -Force -Path $work | Out-Null
    $zip = Join-Path $work 'client.zip'
    Invoke-WebRequest 'https://www.nuget.org/api/v2/package/Microsoft.Trusted.Signing.Client/1.0.95' -OutFile $zip
    Expand-Archive $zip -DestinationPath $work -Force
  }
  $meta = Join-Path $work 'metadata.json'
  @{
    Endpoint = $env:TRUSTED_SIGNING_ENDPOINT
    CodeSigningAccountName = $env:TRUSTED_SIGNING_ACCOUNT
    CertificateProfileName = $env:TRUSTED_SIGNING_PROFILE
  } | ConvertTo-Json | Set-Content $meta
  $with = @('/tr', 'http://timestamp.acs.microsoft.com', '/dlib', $dlib, '/dmdf', $meta)
}

foreach ($f in $Files) {
  & $signtool.FullName sign /v /fd SHA256 /td SHA256 @with $f
  if ($LASTEXITCODE -ne 0) { throw "signtool failed for $f" }
  & $signtool.FullName verify /pa /v $f
  if ($LASTEXITCODE -ne 0) { throw "signature check failed for $f" }
  # signtool accepts a signature without a timestamp, which ends with the
  # certificate.
  if (-not (Get-AuthenticodeSignature $f).TimeStamperCertificate) {
    throw "the signature of $f has no timestamp"
  }
}
