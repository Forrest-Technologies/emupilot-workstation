# Local, read-only host snapshot. Never print command lines, paths or guest names.
[CmdletBinding()]
param([switch] $SelfTest, [switch] $VerifySixClients, [string] $TestExecutable,
      [int] $GuestTestPid, [int] $GuestMiB, [string] $Stage)
$ErrorActionPreference = 'Stop'

function Get-EmuPilotRole {
    param([string] $Image, [string] $Arguments)
    if ($Image -eq 'qemu-img.exe') { return 'Disk conversion' }
    if ($Image -match '^qemu-system-.*\.exe$') { return 'QEMU' }
    if ($Image -match '^vmmem(WSL)?(\.exe)?$') { return 'Host virtualization (unattributed)' }
    if ($Image -notmatch '^emupilot(-workstation|-console)?\.exe$') { return }
    if (!$Arguments) { return 'EmuPilot (unknown)' }
    # Inspect the first switch only. A VM path can itself contain words like mcp.
    $rest = $Arguments -replace '^\s*(?:"[^"]+"|\S+)\s*', ''
    switch -Regex ($rest) {
        '^"?mcp"?(?:\s|$)' { return 'MCP' }
        '^"?--disk-server"?(?:\s|$)' { return 'Disk server' }
        '^"?--lan-switch"?(?:\s|$)' { return 'LAN switch' }
        default { return 'Workstation or console' }
    }
}

if ($SelfTest) {
    foreach ($case in @(
        @('emupilot-workstation.exe', '"C:\Apps and Tools\app.exe" mcp', 'MCP'),
        @('emupilot.exe', 'app.exe --disk-server "vm"', 'Disk server'),
        @('emupilot.exe', 'app.exe --lan-switch x', 'LAN switch'),
        @('emupilot.exe', 'app.exe "test mcp guest.ftvm"', 'Workstation or console'),
        @('emupilot.exe', '', 'EmuPilot (unknown)'),
        @('qemu-img.exe', '', 'Disk conversion'),
        @('qemu-system-x86_64.exe', '', 'QEMU'),
        @('VmmemWSL', '', 'Host virtualization (unattributed)'),
        @('other.exe', 'other.exe mcp', $null)
    )) {
        if ((Get-EmuPilotRole $case[0] $case[1]) -ne $case[2]) { throw 'Unexpected process role' }
    }
    return
}

if ($GuestTestPid) {
    # Measure only the test process and its own QEMU. Working set overlaps
    # private commit and must never be added to it.
    $owner = Get-Process -Id $GuestTestPid
    $guests = @(Get-CimInstance -ClassName Win32_Process -Filter "ParentProcessId = $GuestTestPid AND Name LIKE 'qemu-system-%.exe'")
    $live = $Stage -eq 'active'
    if ($guests.Count -ne [int]$live) { throw "Unexpected QEMU count at $Stage" }
    $memory = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfOS_Memory
    $guest = if ($live) { Get-Process -Id $guests[0].ProcessId }
    [pscustomobject]@{
        Stage = $Stage
        GuestMiB = $GuestMiB
        OwnerPrivateMiB = [math]::Round($owner.PrivateMemorySize64 / 1MB)
        OwnerPeakCommitMiB = [math]::Round($owner.PeakPagedMemorySize64 / 1MB)
        OwnerPeakWorkingSetMiB = [math]::Round($owner.PeakWorkingSet64 / 1MB)
        QemuPrivateMiB = [math]::Round($guest.PrivateMemorySize64 / 1MB)
        QemuPeakCommitMiB = [math]::Round($guest.PeakPagedMemorySize64 / 1MB)
        QemuPeakWorkingSetMiB = [math]::Round($guest.PeakWorkingSet64 / 1MB)
        QemuWorkingSetMiB = [math]::Round($guest.WorkingSet64 / 1MB)
        AvailableMiB = $memory.AvailableMBytes
        CommittedMiB = [math]::Round($memory.CommittedBytes / 1MB)
    } | ConvertTo-Json -Compress
    if ($owner.PeakPagedMemorySize64 -gt 768MB -or $owner.PrivateMemorySize64 -gt 512MB -or $owner.PeakWorkingSet64 -gt 768MB) {
        throw 'Six screen readers exceeded the test owner memory envelope'
    }
    if ($live -and [math]::Max($guest.PrivateMemorySize64, $guest.PeakPagedMemorySize64) -gt (($GuestMiB + 1536) * 1MB)) {
        throw 'QEMU exceeded guest RAM plus the emulation and device allowance'
    }
    return
}

$filter = "Name LIKE 'emupilot%.exe' OR Name LIKE 'qemu-system-%.exe' OR Name = 'qemu-img.exe' OR Name LIKE 'vmmem%'"
$rows = foreach ($process in Get-CimInstance -ClassName Win32_Process -Filter $filter) {
    if ($TestExecutable -and $process.ExecutablePath -ne $TestExecutable) { continue }
    $role = Get-EmuPilotRole $process.Name $process.CommandLine
    if (!$role) { continue }
    [pscustomobject]@{
        Role = $role
        PID = $process.ProcessId
        ParentPID = $process.ParentProcessId
        PrivateCommitMiB = [math]::Round($process.PrivatePageCount / 1MB, 1)
        WorkingSetMiB = [math]::Round($process.WorkingSetSize / 1MB, 1)
        CpuSeconds = [math]::Round(([double]$process.KernelModeTime + $process.UserModeTime) / 1e7, 2)
    }
}
$rows | Sort-Object Role, PID | Format-Table -AutoSize
if ($VerifySixClients) {
    $relays = @($rows | Where-Object { $_.Role -eq 'MCP' })
    $owners = @($rows | Where-Object { $_.Role -eq 'Workstation or console' })
    if ($relays.Count -ne 6 -or $owners.Count -ne 1) { throw 'Expected six relays and one workstation on the isolated runner' }
}
$memory = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfOS_Memory
[pscustomobject]@{
    AvailableMiB = $memory.AvailableMBytes
    CommittedMiB = [math]::Round($memory.CommittedBytes / 1MB)
    CommitLimitMiB = [math]::Round($memory.CommitLimit / 1MB)
    PagesInputPerSec = $memory.PagesInputPersec
} | Format-Table -AutoSize
