$ErrorActionPreference = 'Stop'
$me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$trusted = @($me, 'S-1-5-18', 'S-1-5-32-544')
$root = [IO.Path]::Combine($env:LOCALAPPDATA, 'MemoryForge-Lab', $directory)
foreach ($item in '.', 'keys', "keys\$key", "keys\$key.pub", 'config', 'known_hosts') {
    $path = [IO.Path]::Combine($root, $item)
    $acl = if ([IO.Directory]::Exists($path)) {
        [IO.Directory]::GetAccessControl($path)
    } else {
        [IO.File]::GetAccessControl($path)
    }
    if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $trusted) { exit 1 }
    if ($item -eq '.' -and !$acl.AreAccessRulesProtected) { exit 1 }
    $rules = $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])
    foreach ($rule in $rules) {
        if ($rule.AccessControlType -eq 'Allow' -and
            $rule.IdentityReference.Value -notin $trusted) { exit 1 }
    }
}
