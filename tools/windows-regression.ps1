# Hosted Windows runners can default to Administrators as owner. Match
# desktop file creation in this process tree without changing machine policy.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:MF_RUNNER -ne 'github-hosted') {
    throw 'This entry point is for GitHub-hosted Windows jobs only.'
}
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
Write-Host "Default owner matches current user: $($identity.Owner.Equals($identity.User))"
if (!$identity.Owner.Equals($identity.User)) {
    Add-Type -TypeDefinition @"
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class FixtureOwner {
    [DllImport("advapi32.dll", SetLastError=true)]
    static extern bool OpenProcessToken(IntPtr process, uint access, out SafeAccessTokenHandle token);
    [DllImport("advapi32.dll", SetLastError=true)]
    static extern bool SetTokenInformation(SafeAccessTokenHandle token, int kind, ref IntPtr owner, int length);

    public static void UseCurrentUser(IntPtr process, byte[] sid) {
        SafeAccessTokenHandle token;
        if (!OpenProcessToken(process, 0x80 /* TOKEN_ADJUST_DEFAULT */, out token))
            throw new Win32Exception();
        using (token) {
            var pinned = GCHandle.Alloc(sid, GCHandleType.Pinned);
            try {
                var ptr = pinned.AddrOfPinnedObject();
                if (!SetTokenInformation(token, 4 /* TokenOwner */, ref ptr, IntPtr.Size))
                    throw new Win32Exception();
            } finally { pinned.Free(); }
        }
    }
}
"@
    $sid = [byte[]]::new($identity.User.BinaryLength)
    $identity.User.GetBinaryForm($sid, 0)
    [FixtureOwner]::UseCurrentUser([Diagnostics.Process]::GetCurrentProcess().Handle, $sid)
}
$env:TEMP = $env:TMP = Join-Path $env:RUNNER_TEMP 'mf-fixtures'
New-Item -ItemType Directory -Path $env:TEMP | Out-Null
$probe = Join-Path $env:TEMP 'owner-check'
node -e "require('fs').writeFileSync(process.argv[1], 'fixture')" $probe
if ($LASTEXITCODE -or !(Get-Acl -LiteralPath $probe).GetOwner([Security.Principal.SecurityIdentifier]).Equals($identity.User)) {
    throw 'Test files must be owned by the current user.'
}
npm run lab:stage
exit $LASTEXITCODE
