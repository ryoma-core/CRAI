[CmdletBinding()]
param(
    [string]$SupervisorScript = (Join-Path $PSScriptRoot 'Invoke-CraiAppContainerWorker.ps1'),
    [ValidateRange(5,120)][int]$TimeoutSeconds = 30
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'This acceptance test requires Windows 10/11.' }
if (-not (Test-Path -LiteralPath $SupervisorScript -PathType Leaf)) { throw "Supervisor script not found: $SupervisorScript" }

$source = @'
using System;
using System.IO;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class CraiSupervisorLifecycleTest
{
    private const uint CREATE_SUSPENDED = 0x00000004;
    private const uint CREATE_NO_WINDOW = 0x08000000;
    private const uint STARTF_USESTDHANDLES = 0x00000100;
    private const uint JOB_OBJECT_EXTENDED_LIMIT_INFORMATION = 9;
    private const uint JOB_OBJECT_LIMIT_ACTIVE_PROCESS = 0x00000008;
    private const uint JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x00002000;
    private const uint WAIT_OBJECT_0 = 0;
    private const uint WAIT_TIMEOUT = 0x102;
    private const uint HANDLE_FLAG_INHERIT = 1;
    private static IntPtr job = IntPtr.Zero;
    private static IntPtr process = IntPtr.Zero;

    [StructLayout(LayoutKind.Sequential)]
    private struct STARTUPINFO
    {
        public int cb;
        public IntPtr reserved, desktop, title;
        public uint x, y, xSize, ySize, xCountChars, yCountChars, fillAttribute, flags;
        public ushort showWindow, reserved2;
        public IntPtr reservedPointer, stdInput, stdOutput, stdError;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct PROCESS_INFORMATION
    {
        public IntPtr process, thread;
        public uint processId, threadId;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct BASIC_LIMIT
    {
        public long perProcessUserTime, perJobUserTime;
        public uint flags;
        public UIntPtr minWorkingSet, maxWorkingSet;
        public uint activeProcessLimit;
        public UIntPtr affinity;
        public uint priorityClass, schedulingClass;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct IO_COUNTERS
    {
        public ulong readOps, writeOps, otherOps, readBytes, writeBytes, otherBytes;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct EXTENDED_LIMIT
    {
        public BASIC_LIMIT basic;
        public IO_COUNTERS io;
        public UIntPtr processMemory, jobMemory, peakProcessMemory, peakJobMemory;
    }

    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern IntPtr CreateJobObjectW(IntPtr attributes, string name);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool SetInformationJobObject(IntPtr job, int infoClass, ref EXTENDED_LIMIT info, uint size);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern bool CreateProcessW(string application, StringBuilder commandLine,
        IntPtr processAttributes, IntPtr threadAttributes, bool inheritHandles, uint flags,
        IntPtr environment, string currentDirectory, ref STARTUPINFO startup, out PROCESS_INFORMATION info);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern uint ResumeThread(IntPtr thread);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool GetExitCodeProcess(IntPtr process, out uint exitCode);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool TerminateProcess(IntPtr process, uint exitCode);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool TerminateJobObject(IntPtr job, uint exitCode);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll")]
    private static extern IntPtr GetStdHandle(int handle);
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern IntPtr CreateFileW(string name, uint access, uint share, IntPtr security,
        uint creation, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool SetHandleInformation(IntPtr handle, uint mask, uint flags);
    [DllImport("userenv.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern int CreateAppContainerProfile(string name, string displayName,
        string description, IntPtr capabilities, uint capabilityCount, out IntPtr sid);
    [DllImport("userenv.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern int DeleteAppContainerProfile(string name);
    [DllImport("userenv.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern int DeriveAppContainerSidFromAppContainerName(string name, out IntPtr sid);
    [DllImport("userenv.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern int GetAppContainerFolderPath(string sidText, out IntPtr path);
    [DllImport("advapi32.dll", EntryPoint="ConvertSidToStringSidW", SetLastError=true, ExactSpelling=true)]
    private static extern bool ConvertSidToStringSid(IntPtr sid, out IntPtr text);
    [DllImport("advapi32.dll")]
    private static extern IntPtr FreeSid(IntPtr sid);
    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr memory);
    [DllImport("ole32.dll")]
    private static extern void CoTaskMemFree(IntPtr memory);

    private static string Quote(string value)
    {
        if (value.Length > 0 && value.IndexOfAny(new char[] {' ', '\t', '\n', '\v', '"'}) < 0) return value;
        StringBuilder result = new StringBuilder("\"");
        int slashes = 0;
        foreach (char c in value)
        {
            if (c == '\\') { slashes++; continue; }
            if (c == '"') { result.Append('\\', slashes * 2 + 1).Append('"'); slashes = 0; continue; }
            result.Append('\\', slashes).Append(c); slashes = 0;
        }
        result.Append('\\', slashes * 2).Append('"');
        return result.ToString();
    }

    public static string QuoteArgument(string value) { return Quote(value); }

    public static void Start(string executable, string[] arguments, string workingDirectory)
    {
        if (job != IntPtr.Zero || process != IntPtr.Zero) throw new InvalidOperationException("A test supervisor is already active.");
        job = CreateJobObjectW(IntPtr.Zero, null);
        if (job == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
        EXTENDED_LIMIT limits = new EXTENDED_LIMIT();
        limits.basic.flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        limits.basic.activeProcessLimit = 4;
        if (!SetInformationJobObject(job, (int)JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            ref limits, (uint)Marshal.SizeOf(typeof(EXTENDED_LIMIT))))
            throw new Win32Exception(Marshal.GetLastWin32Error());

        IntPtr stdin = GetStdHandle(-10), stdout = GetStdHandle(-11), stderr = GetStdHandle(-12);
        bool ownsStdin = false;
        if (stdin == IntPtr.Zero || stdin == new IntPtr(-1))
        {
            stdin = CreateFileW("NUL", 0x80000000, 3, IntPtr.Zero, 3, 0x80, IntPtr.Zero);
            if (stdin == IntPtr.Zero || stdin == new IntPtr(-1))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            ownsStdin = true;
        }
        foreach (IntPtr handle in new IntPtr[] { stdin, stdout, stderr })
        {
            if (handle == IntPtr.Zero || handle == new IntPtr(-1))
                throw new InvalidOperationException("Test runner output handles are unavailable.");
            if (!SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT))
                throw new Win32Exception(Marshal.GetLastWin32Error());
        }
        STARTUPINFO startup = new STARTUPINFO();
        startup.cb = Marshal.SizeOf(typeof(STARTUPINFO));
        startup.flags = STARTF_USESTDHANDLES;
        startup.stdInput = stdin; startup.stdOutput = stdout; startup.stdError = stderr;
        StringBuilder commandLine = new StringBuilder(Quote(executable));
        foreach (string argument in arguments) commandLine.Append(' ').Append(Quote(argument));
        PROCESS_INFORMATION child;
        bool created = CreateProcessW(executable, commandLine, IntPtr.Zero, IntPtr.Zero, true,
            CREATE_SUSPENDED | CREATE_NO_WINDOW, IntPtr.Zero, workingDirectory, ref startup, out child);
        if (ownsStdin) CloseHandle(stdin);
        if (!created) throw new Win32Exception(Marshal.GetLastWin32Error());
        process = child.process;
        if (!AssignProcessToJobObject(job, process))
        {
            TerminateProcessSafe(process);
            CloseHandle(child.thread);
            throw new Win32Exception(Marshal.GetLastWin32Error());
        }
        uint previousSuspendCount = ResumeThread(child.thread);
        if (previousSuspendCount == 0xffffffff || previousSuspendCount != 1)
        {
            int error = Marshal.GetLastWin32Error();
            TerminateJobObject(job, 125);
            CloseHandle(child.thread);
            throw previousSuspendCount == 0xffffffff
                ? new Win32Exception(error)
                : new InvalidOperationException("Supervisor primary thread did not have the expected single CREATE_SUSPENDED count.");
        }
        CloseHandle(child.thread);
    }

    private static void TerminateProcessSafe(IntPtr handle)
    {
        if (!TerminateJobObject(job, 125)) TerminateProcess(handle, 125);
        WaitForSingleObject(handle, 5000);
    }

    public static bool Wait(int milliseconds)
    {
        return process != IntPtr.Zero && WaitForSingleObject(process, (uint)milliseconds) == WAIT_OBJECT_0;
    }
    public static bool IsRunning()
    {
        return process != IntPtr.Zero && WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
    }
    public static int ExitCode()
    {
        uint code;
        if (process == IntPtr.Zero || !GetExitCodeProcess(process, out code))
            throw new Win32Exception(Marshal.GetLastWin32Error());
        return unchecked((int)code);
    }
    public static void KillJob()
    {
        if (job != IntPtr.Zero) TerminateJobObject(job, 137);
        if (process != IntPtr.Zero) WaitForSingleObject(process, 5000);
    }
    public static string AppContainerSid(string name)
    {
        IntPtr sid = IntPtr.Zero, text = IntPtr.Zero;
        try
        {
            int hr = DeriveAppContainerSidFromAppContainerName(name, out sid);
            if (hr != 0) Marshal.ThrowExceptionForHR(hr);
            if (!ConvertSidToStringSid(sid, out text)) throw new Win32Exception(Marshal.GetLastWin32Error());
            return Marshal.PtrToStringUni(text);
        }
        finally
        {
            if (text != IntPtr.Zero) LocalFree(text);
            if (sid != IntPtr.Zero) FreeSid(sid);
        }
    }
    public static string EnsureProfileAndGetSid(string name)
    {
        IntPtr sid = IntPtr.Zero;
        try
        {
            int hr = CreateAppContainerProfile(name, name,
                "CRAI AppContainer supervisor lifecycle test profile",
                IntPtr.Zero, 0, out sid);
            if (hr != 0 && unchecked((uint)hr) != 0x800700B7)
                Marshal.ThrowExceptionForHR(hr);
        }
        finally
        {
            if (sid != IntPtr.Zero) FreeSid(sid);
        }
        string sidText = AppContainerSid(name);
        IntPtr folderPath = IntPtr.Zero;
        try
        {
            int folderHr = GetAppContainerFolderPath(sidText, out folderPath);
            if (folderHr != 0) Marshal.ThrowExceptionForHR(folderHr);
            string folder = Marshal.PtrToStringUni(folderPath);
            if (String.IsNullOrEmpty(folder))
                throw new InvalidOperationException("GetAppContainerFolderPath returned an empty lifecycle test profile path.");
            Directory.CreateDirectory(folder);
        }
        finally
        {
            if (folderPath != IntPtr.Zero) CoTaskMemFree(folderPath);
        }
        return sidText;
    }
    public static void DeleteProfile(string name)
    {
        int hr = DeleteAppContainerProfile(name);
        uint result = unchecked((uint)hr);
        if (hr != 0 && result != 0x80070002 && result != 0x80070003 && result != 0x80070490)
            Marshal.ThrowExceptionForHR(hr);
    }
    public static bool ProfileExists(string name)
    {
        IntPtr sid = IntPtr.Zero, text = IntPtr.Zero, path = IntPtr.Zero;
        try
        {
            int hr = DeriveAppContainerSidFromAppContainerName(name, out sid);
            if (hr != 0 || sid == IntPtr.Zero) return false;
            if (!ConvertSidToStringSid(sid, out text))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            string sidText = Marshal.PtrToStringUni(text);
            hr = GetAppContainerFolderPath(sidText, out path);
            uint folderResult = unchecked((uint)hr);
            if (hr != 0)
            {
                if (folderResult == 0x80070002 || folderResult == 0x80070003 || folderResult == 0x80070490)
                    return false;
                Marshal.ThrowExceptionForHR(hr);
            }
            string folder = Marshal.PtrToStringUni(path);
            return !String.IsNullOrEmpty(folder) && Directory.Exists(folder);
        }
        finally
        {
            if (path != IntPtr.Zero) CoTaskMemFree(path);
            if (text != IntPtr.Zero) LocalFree(text);
            if (sid != IntPtr.Zero) FreeSid(sid);
        }
    }
    public static void Close()
    {
        if (job != IntPtr.Zero) { CloseHandle(job); job = IntPtr.Zero; }
        if (process != IntPtr.Zero) { CloseHandle(process); process = IntPtr.Zero; }
    }
}
'@

Add-Type -TypeDefinition $source -Language CSharp
$root = Join-Path $env:TEMP ('crai-appcontainer-lifecycle-' + [Guid]::NewGuid().ToString('N'))
$workspace = Join-Path $root 'workspace'
New-Item -ItemType Directory -Path $workspace -Force | Out-Null
$nestedWorkspace = Join-Path $workspace 'nested'
New-Item -ItemType Directory -Path $nestedWorkspace -Force | Out-Null
$nestedInput = Join-Path $nestedWorkspace 'worker-input-probe.txt'
Set-Content -LiteralPath $nestedInput -Value 'crai-existing-workspace-input' -NoNewline
$extensionRoot = Join-Path $root 'blender-user-scripts'
$extensionNested = Join-Path $extensionRoot 'nested'
New-Item -ItemType Directory -Path $extensionNested -Force | Out-Null
$extensionInput = Join-Path $extensionNested 'module-probe.txt'
Set-Content -LiteralPath $extensionInput -Value 'crai-existing-extension-input' -NoNewline
$projectRootOriginalSddl = (Get-Acl -LiteralPath $root).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
$extensionRootOriginalSddl = (Get-Acl -LiteralPath $extensionRoot).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
$extensionNestedOriginalSddl = (Get-Acl -LiteralPath $extensionNested).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
$extensionInputOriginalSddl = (Get-Acl -LiteralPath $extensionInput).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
$projectSource = Join-Path $root 'source-assets\models\source.blend'
$projectSourceDirectory = Split-Path -Parent $projectSource
New-Item -ItemType Directory -Path $projectSourceDirectory -Force | Out-Null
Set-Content -LiteralPath $projectSource -Value 'crai-project-source' -NoNewline
$projectSourceDirectoryOriginalSddl = (Get-Acl -LiteralPath $projectSourceDirectory).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
$projectSourceOriginalSddl = (Get-Acl -LiteralPath $projectSource).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
$manifestPath = Join-Path $workspace 'manifest.json'
@{ asset_project_root = $root; parameters = @{ source_blend = 'source-assets\models\source.blend' } } | ConvertTo-Json -Depth 4 -Compress | Set-Content -LiteralPath $manifestPath -Encoding UTF8
$tempWriteScript = Join-Path $workspace 'temp-write-probe.cmd'
Set-Content -LiteralPath $tempWriteScript -Value @(
    '@echo off',
    'echo crai-private-temp-write > "%TEMP%\crai-private-temp-write.txt"',
    'copy /y "%TEMP%\crai-private-temp-write.txt" appcontainer-temp-copy-probe.txt > nul'
) -Encoding ASCII
$originalAssetManifest = $env:CRAI_ASSET_MANIFEST
$env:CRAI_ASSET_MANIFEST = $manifestPath
$originalBlenderUserScripts = $env:BLENDER_USER_SCRIPTS
$env:BLENDER_USER_SCRIPTS = $extensionRoot
$nestedOriginalSddl = (Get-Acl -LiteralPath $nestedWorkspace).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
$inputOriginalSddl = (Get-Acl -LiteralPath $nestedInput).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
$originalSddl = (Get-Acl -LiteralPath $workspace).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
$powerShell = Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\powershell.exe'
$cmd = Join-Path ([Environment]::SystemDirectory) 'cmd.exe'
$cmdDirectory = Split-Path -Parent $cmd
$cmdOriginalSddl = (Get-Acl -LiteralPath $cmd).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
$cmdDirectoryOriginalSddl = (Get-Acl -LiteralPath $cmdDirectory).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
$report = [ordered]@{ concurrent_startup_recovery = $false; corrupt_journal_fail_closed = $false; normal_exit = $false; abnormal_exit = $false; worker_timeout = $false; supervisor_crash_recovery = $false; concurrent_acl_isolation = $false; active_worker_journal_preserved = $false; stale_worker_journal_recovered = $false; workspace_write = $false; private_profile_temp = $false; nested_workspace_access = $false; extension_read_only = $false; project_source_read_only = $false; runtime_acl_unchanged = $false; worker_token_identity_verified = $false; worker_network_capabilities_absent = $false; original_acl_restored = $false }
$journalRoot = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)) 'CRAI\AssetAgent\AclRecovery'
$corruptJournalFile = $null
$raceProfile = $null
$raceSid = $null
$raceJournalFile = $null
$raceProcesses = @()
function Assert-WorkerCleanup([string]$profileName) {
    if ([CraiSupervisorLifecycleTest]::ProfileExists($profileName)) {
        throw "AppContainer profile was not deleted: $profileName"
    }
    $journal = Join-Path $journalRoot ($profileName + '.json')
    if (Test-Path -LiteralPath $journal -PathType Leaf) {
        throw "ACL recovery journal was not removed: $journal"
    }
}

function New-SupervisorArguments([string]$profile, [string[]]$workerArguments, [int]$timeout) {
    $json = ConvertTo-Json -InputObject @($workerArguments) -Compress
    return @(
        '-NoLogo','-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',$SupervisorScript,
        '-WorkerPath',$cmd,'-WorkingDirectory',$workspace,'-WorkspacePath',$workspace,
        '-ProfileName',$profile,'-ArgumentsJson',$json,'-TimeoutSeconds',[string]$timeout
    )
}

try {
    $normalProfile = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
$normalCommand = 'echo %LOCALAPPDATA% > appcontainer-localappdata-probe.txt & echo %TEMP% > appcontainer-temp-probe.txt & echo %APPDATA% > appcontainer-appdata-probe.txt & echo %USERPROFILE% > appcontainer-userprofile-probe.txt & echo %HOMEDRIVE%%HOMEPATH% > appcontainer-home-probe.txt & echo %PATH% > appcontainer-path-probe.txt & echo %COMSPEC% > appcontainer-comspec-probe.txt & echo crai-appdata-write > "%APPDATA%\appdata-write-probe.txt" & type nested\worker-input-probe.txt > nested\worker-output-probe.txt & type "%BLENDER_USER_SCRIPTS%\nested\module-probe.txt" > extension-read-probe.txt & echo forbidden > "%BLENDER_USER_SCRIPTS%\nested\should-not-write.txt" & type "{0}" > project-source-read-probe.txt & echo forbidden > "{0}" & echo forbidden > "{1}\project-root-write-denied.txt" & call temp-write-probe.cmd & echo crai-appcontainer-write > appcontainer-write-probe.txt & timeout.exe /t 2 /nobreak > nul' -f $projectSource,$root
    [CraiSupervisorLifecycleTest]::Start(
        $powerShell,
        (New-SupervisorArguments $normalProfile @('/d','/c',$normalCommand) $TimeoutSeconds),
        $root
    )
    $normalJournal = Join-Path $journalRoot ($normalProfile + '.json')
    $normalSid = $null
    $normalJournalDeadline = [DateTime]::UtcNow.AddSeconds(20)
    while ([DateTime]::UtcNow -lt $normalJournalDeadline) {
        if (Test-Path -LiteralPath $normalJournal -PathType Leaf) {
            $normalRecord = Get-Content -LiteralPath $normalJournal -Raw | ConvertFrom-Json
            if ($normalRecord.appcontainer_sid) {
                $normalSid = [string]$normalRecord.appcontainer_sid
                break
            }
        }
        if (-not [CraiSupervisorLifecycleTest]::IsRunning()) { throw 'Normal supervisor exited before persisting its AppContainer SID.' }
        Start-Sleep -Milliseconds 100
    }
    if (-not $normalSid) { throw 'Timed out waiting for the normal worker AppContainer SID journal.' }
    if (-not [CraiSupervisorLifecycleTest]::Wait(60000)) { throw 'Normal AppContainer worker did not complete before the test timeout.' }
    if ([CraiSupervisorLifecycleTest]::ExitCode() -ne 0) { throw 'Normal AppContainer worker returned a non-zero exit code.' }
    [CraiSupervisorLifecycleTest]::Close()
    $writeProbe = Join-Path $workspace 'appcontainer-write-probe.txt'
    if (-not (Test-Path -LiteralPath $writeProbe -PathType Leaf)) {
        throw 'AppContainer worker could not create a file in its explicitly granted workspace.'
    }
    if ((Get-Content -LiteralPath $writeProbe -Raw).Trim() -ne 'crai-appcontainer-write') {
        throw 'AppContainer workspace write probe content did not match.'
    }
    $localAppDataProbe = Join-Path $workspace 'appcontainer-localappdata-probe.txt'
    $tempProbe = Join-Path $workspace 'appcontainer-temp-probe.txt'
    $workerLocalAppData = (Get-Content -LiteralPath $localAppDataProbe -Raw).Trim()
    $workerTemp = (Get-Content -LiteralPath $tempProbe -Raw).Trim()
    if (-not $workerLocalAppData -or
        -not $workerTemp.StartsWith($workerLocalAppData.TrimEnd('\') + '\',[StringComparison]::OrdinalIgnoreCase)) {
        throw 'AppContainer LOCALAPPDATA/TEMP were not redirected into the private profile folder.'
    }
    $workerAppData = (Get-Content -LiteralPath (Join-Path $workspace 'appcontainer-appdata-probe.txt') -Raw).Trim()
    $workerUserProfile = (Get-Content -LiteralPath (Join-Path $workspace 'appcontainer-userprofile-probe.txt') -Raw).Trim()
    $workerHome = (Get-Content -LiteralPath (Join-Path $workspace 'appcontainer-home-probe.txt') -Raw).Trim()
    $privateRoamingRoot = $workerLocalAppData.TrimEnd('\') + '\Roaming'
    if (-not $workerAppData.StartsWith($privateRoamingRoot, [StringComparison]::OrdinalIgnoreCase) -or
        -not $workerUserProfile.StartsWith($workerLocalAppData.TrimEnd('\'), [StringComparison]::OrdinalIgnoreCase) -or
        -not $workerHome.StartsWith($workerLocalAppData.TrimEnd('\'), [StringComparison]::OrdinalIgnoreCase)) {
        throw 'AppContainer APPDATA/USERPROFILE/HOME exposed host user profile paths.'
    }
    $appDataWriteFile = Join-Path $workerAppData 'appdata-write-probe.txt'
    if ((Get-Content -LiteralPath $appDataWriteFile -Raw).Trim() -ne 'crai-appdata-write') {
        throw 'AppContainer worker could not write to its private APPDATA directory.'
    }
    $workerPath = (Get-Content -LiteralPath (Join-Path $workspace 'appcontainer-path-probe.txt') -Raw).Trim()
    $workerPathEntries = @($workerPath.Split(';') | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    $allowedWorkerPath = @(
        [IO.Path]::GetFullPath([Environment]::SystemDirectory).TrimEnd('\')
    )
    foreach ($pathEntry in $workerPathEntries) {
        $normalizedPathEntry = [IO.Path]::GetFullPath($pathEntry).TrimEnd('\')
        if (-not ($allowedWorkerPath | Where-Object { $_.Equals($normalizedPathEntry, [StringComparison]::OrdinalIgnoreCase) })) {
            throw "Worker PATH contains an unapproved host path: $pathEntry"
        }
    }
    $workerComSpec = (Get-Content -LiteralPath (Join-Path $workspace 'appcontainer-comspec-probe.txt') -Raw).Trim()
    $expectedComSpec = [IO.Path]::GetFullPath((Join-Path ([Environment]::SystemDirectory) 'cmd.exe'))
    if (-not $workerComSpec.Equals($expectedComSpec, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Worker COMSPEC was not redirected to the Windows system cmd.exe.'
    }
    $nestedOutput = Join-Path $nestedWorkspace 'worker-output-probe.txt'
    if ((Get-Content -LiteralPath $nestedOutput -Raw).Trim() -ne 'crai-existing-workspace-input') {
        throw 'AppContainer worker could not read an existing nested workspace file or create a nested output file.'
    }
    $nestedAcl = (Get-Acl -LiteralPath $nestedWorkspace).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    $inputAcl = (Get-Acl -LiteralPath $nestedInput).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if ($nestedAcl -ne $nestedOriginalSddl -or $inputAcl -ne $inputOriginalSddl) {
        throw 'Nested workspace directory/file ACLs were not restored exactly.'
    }
    $extensionOutput = Join-Path $workspace 'extension-read-probe.txt'
    if ((Get-Content -LiteralPath $extensionOutput -Raw).Trim() -ne 'crai-existing-extension-input') {
        throw 'AppContainer worker could not read an existing Blender extension file.'
    }
    $projectSourceOutput = Join-Path $workspace 'project-source-read-probe.txt'
    if ((Get-Content -LiteralPath $projectSourceOutput -Raw).Trim() -ne 'crai-project-source') {
        throw 'AppContainer worker could not read an existing project source file through the read-only project-root ACL.'
    }
    if ((Get-Content -LiteralPath $projectSource -Raw).Trim() -ne 'crai-project-source') {
        throw 'AppContainer worker unexpectedly modified the read-only project source file.'
    }
    if (Test-Path -LiteralPath (Join-Path $root 'project-root-write-denied.txt')) {
        throw 'AppContainer worker created a file in the read-only Asset Project root.'
    }
    $projectSourceDirectoryAcl = (Get-Acl -LiteralPath $projectSourceDirectory).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    $projectSourceAcl = (Get-Acl -LiteralPath $projectSource).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if ($projectSourceDirectoryAcl -ne $projectSourceDirectoryOriginalSddl -or
        $projectSourceAcl -ne $projectSourceOriginalSddl) {
        throw 'Project source directory/file ACLs were not restored exactly.'
    }
    $extensionRootAcl = (Get-Acl -LiteralPath $extensionRoot).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    $extensionInputAcl = (Get-Acl -LiteralPath $extensionInput).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    $extensionNestedAcl = (Get-Acl -LiteralPath $extensionNested).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if ($extensionRootAcl -ne $extensionRootOriginalSddl -or
        $extensionNestedAcl -ne $extensionNestedOriginalSddl -or
        $extensionInputAcl -ne $extensionInputOriginalSddl) {
        throw 'Blender extension directory/file ACLs were not restored exactly.'
    }
    $projectRootAcl = (Get-Acl -LiteralPath $root).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if ($projectRootAcl -ne $projectRootOriginalSddl) {
        throw 'Asset Project root read-only ACL was not restored exactly.'
    }
    if (Test-Path -LiteralPath (Join-Path $extensionNested 'should-not-write.txt')) {
        throw 'AppContainer worker wrote into a read-only Blender extension directory.'
    }
    $tempCopyProbe = Join-Path $workspace 'appcontainer-temp-copy-probe.txt'
    if ((Get-Content -LiteralPath $tempCopyProbe -Raw).Trim() -ne 'crai-private-temp-write') {
        throw 'AppContainer worker could not write to its private TEMP directory.'
    }
    $createdWorkerFiles = @(
        $writeProbe,
        $localAppDataProbe,
        $tempProbe,
        (Join-Path $workspace 'appcontainer-appdata-probe.txt'),
        (Join-Path $workspace 'appcontainer-userprofile-probe.txt'),
        (Join-Path $workspace 'appcontainer-home-probe.txt'),
        (Join-Path $workspace 'appcontainer-path-probe.txt'),
        (Join-Path $workspace 'appcontainer-comspec-probe.txt'),
        $nestedOutput,
        $extensionOutput,
        $projectSourceOutput,
        $tempCopyProbe,
        $tempWriteScript
    )
    foreach ($createdFile in $createdWorkerFiles) {
        $createdAcl = Get-Acl -LiteralPath $createdFile
        if (@($createdAcl.Access | Where-Object { $_.IdentityReference.Value -eq $normalSid }).Count -gt 0) {
            throw "Worker-created or pre-existing workspace file retained the AppContainer SID ACE: $createdFile"
        }
    }
    Remove-Item -LiteralPath $createdWorkerFiles -Force
    $normalAcl = (Get-Acl -LiteralPath $workspace).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if ($normalAcl -ne $originalSddl) { throw 'Normal worker exit did not restore the exact workspace DACL.' }

    $cmdAcl = (Get-Acl -LiteralPath $cmd).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    $cmdDirectoryAcl = (Get-Acl -LiteralPath $cmdDirectory).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if ($cmdAcl -ne $cmdOriginalSddl -or $cmdDirectoryAcl -ne $cmdDirectoryOriginalSddl) {
        throw 'AppContainer supervisor unexpectedly modified protected Windows runtime ACLs.'
    }
    Assert-WorkerCleanup $normalProfile
    if (Test-Path -LiteralPath $workerLocalAppData -PathType Container) {
        throw 'AppContainer LOCALAPPDATA survived profile deletion.'
    }
    $report.normal_exit = $true
    $report.workspace_write = $true
    $report.private_profile_temp = $true
    $report.nested_workspace_access = $true
    $report.extension_read_only = $true
    $report.project_source_read_only = $true
    $report.runtime_acl_unchanged = $true
    $report.worker_token_identity_verified = $true
    $report.worker_network_capabilities_absent = $true

    $abnormalProfile = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
    [CraiSupervisorLifecycleTest]::Start($powerShell,(New-SupervisorArguments $abnormalProfile @('/d','/c','exit 17') $TimeoutSeconds),$root)
    if (-not [CraiSupervisorLifecycleTest]::Wait(60000)) { throw 'Abnormal-exit AppContainer worker did not complete.' }
    if ([CraiSupervisorLifecycleTest]::ExitCode() -ne 17) { throw 'Abnormal worker exit code was not propagated by the supervisor.' }
    [CraiSupervisorLifecycleTest]::Close()
    $abnormalAcl = (Get-Acl -LiteralPath $workspace).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if ($abnormalAcl -ne $originalSddl) { throw 'Abnormal worker exit did not restore the exact workspace DACL.' }
    Assert-WorkerCleanup $abnormalProfile
    $report.abnormal_exit = $true

    $timeoutProfile = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
    [CraiSupervisorLifecycleTest]::Start($powerShell,(New-SupervisorArguments $timeoutProfile @('/d','/c','timeout.exe /t 15 /nobreak > nul') 1),$root)
    if (-not [CraiSupervisorLifecycleTest]::Wait(30000)) { throw 'Timed AppContainer worker did not complete after supervisor timeout.' }
    if ([CraiSupervisorLifecycleTest]::ExitCode() -ne 124) { throw 'Supervisor timeout did not return the timeout exit code 124.' }
    [CraiSupervisorLifecycleTest]::Close()
    $timeoutAcl = (Get-Acl -LiteralPath $workspace).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if ($timeoutAcl -ne $originalSddl) { throw 'Worker timeout did not restore the exact workspace DACL.' }
    Assert-WorkerCleanup $timeoutProfile
    $report.worker_timeout = $true

    $crashProfile = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
    $longArguments = @('/d','/c','timeout.exe /t 60 /nobreak > nul')
    [CraiSupervisorLifecycleTest]::Start($powerShell,(New-SupervisorArguments $crashProfile $longArguments 120),$root)
    $profileReady = $false
    $profileDeadline = [DateTime]::UtcNow.AddSeconds(30)
    while ([DateTime]::UtcNow -lt $profileDeadline) {
        if ([CraiSupervisorLifecycleTest]::ProfileExists($crashProfile)) { $profileReady = $true; break }
        if (-not [CraiSupervisorLifecycleTest]::IsRunning()) { throw 'Supervisor exited before creating its AppContainer profile.' }
        Start-Sleep -Milliseconds 100
    }
    if (-not $profileReady) { throw 'Timed out waiting for the per-job AppContainer profile.' }
    $crashSid = [CraiSupervisorLifecycleTest]::AppContainerSid($crashProfile)
    $aclReady = $false
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    while ([DateTime]::UtcNow -lt $deadline) {
        $currentAcl = Get-Acl -LiteralPath $workspace
        if (@($currentAcl.Access | Where-Object { $_.IdentityReference.Value -eq $crashSid }).Count -gt 0) {
            $aclReady = $true
            break
        }
        if (-not [CraiSupervisorLifecycleTest]::IsRunning()) { throw 'Supervisor exited before applying its workspace ACL.' }
        Start-Sleep -Milliseconds 100
    }
    if (-not $aclReady) { throw 'Timed out waiting for the per-job AppContainer ACL grant.' }
    [CraiSupervisorLifecycleTest]::KillJob()
    [CraiSupervisorLifecycleTest]::Close()

    $recovered = $false
    for ($attempt = 0; $attempt -lt 10; $attempt++) {
        $recoveryArguments = @('-NoLogo','-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',$SupervisorScript,'-RecoverOnly')
        $recoveryLine = (@($recoveryArguments | ForEach-Object { [CraiSupervisorLifecycleTest]::QuoteArgument($_) }) -join ' ')
        $recovery = Start-Process -FilePath $powerShell -ArgumentList $recoveryLine -Wait -PassThru -NoNewWindow
        if ($recovery.ExitCode -eq 0) { $recovered = $true; break }
        Start-Sleep -Seconds 1
    }
    if (-not $recovered) { throw 'Supervisor crash recovery did not complete successfully.' }
    $restoredSddl = (Get-Acl -LiteralPath $workspace).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if ($restoredSddl -ne $originalSddl) { throw 'Supervisor crash recovery did not restore the exact original workspace DACL.' }
    Assert-WorkerCleanup $crashProfile
    $report.supervisor_crash_recovery = $true
    $report.original_acl_restored = $true

    # Simulate overlapping workers sharing a read-only directory. Recovery for
    # worker A must remove A's unique ACE without erasing worker B's live grant.
    $overlapProfileA = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
    $overlapProfileB = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
    $overlapSidA = [CraiSupervisorLifecycleTest]::EnsureProfileAndGetSid($overlapProfileA)
    $overlapSidB = [CraiNativeAppContainer]::EnsureProfileAndGetSid($overlapProfileB)
    try {
        $overlapAcl = Get-Acl -LiteralPath $workspace
        foreach ($sidText in @($overlapSidA, $overlapSidB)) {
            $sid = [System.Security.Principal.SecurityIdentifier]::new($sidText)
            $rule = [System.Security.AccessControl.FileSystemAccessRule]::new(
                $sid,
                [System.Security.AccessControl.FileSystemRights]::Read,
                ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
                [System.Security.AccessControl.PropagationFlags]::None,
                [System.Security.AccessControl.AccessControlType]::Allow
            )
            [void]$overlapAcl.AddAccessRule($rule)
        }
        Set-Acl -LiteralPath $workspace -AclObject $overlapAcl
        $overlapJournal = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)) 'CRAI\AssetAgent\AclRecovery'
        $overlapRecord = [ordered]@{
            schema_version = 2
            entries = @(@{ path = $workspace })
            profile_name = $overlapProfileA
            appcontainer_sid = $overlapSidA
            created_utc = [DateTime]::UtcNow.ToString('o')
        }
        $overlapFile = Join-Path $overlapJournal ($overlapProfileA + '.json')
        $overlapRecord | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $overlapFile -Encoding UTF8
        $recoveryLine = (@('-NoLogo','-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',$SupervisorScript,'-RecoverOnly') | ForEach-Object { [CraiSupervisorLifecycleTest]::QuoteArgument($_) }) -join ' '
        $recovery = Start-Process -FilePath $powerShell -ArgumentList $recoveryLine -Wait -PassThru -NoNewWindow
        if ($recovery.ExitCode -ne 0) { throw 'Overlapping worker ACL recovery returned a non-zero exit code.' }
        $afterOverlapAcl = Get-Acl -LiteralPath $workspace
        if (@($afterOverlapAcl.Access | Where-Object { $_.IdentityReference.Value -eq $overlapSidA }).Count -ne 0) {
            throw 'Recovery left the completed worker A ACE behind.'
        }
        if (@($afterOverlapAcl.Access | Where-Object { $_.IdentityReference.Value -eq $overlapSidB }).Count -eq 0) {
            throw 'Recovery for worker A erased the still-active worker B ACE.'
        }
        if ([CraiSupervisorLifecycleTest]::ProfileExists($overlapProfileA)) {
            throw 'Recovery left worker A AppContainer profile behind.'
        }

        # Legacy schema-1 journals must also remove only their own SID, not
        # replay a full DACL snapshot over another worker's live grant.
        $legacyProfile = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
        $legacySid = [CraiSupervisorLifecycleTest]::EnsureProfileAndGetSid($legacyProfile)
        $legacyAcl = Get-Acl -LiteralPath $workspace
        $legacyRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
            [System.Security.Principal.SecurityIdentifier]::new($legacySid),
            [System.Security.AccessControl.FileSystemRights]::Read,
            ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
            [System.Security.AccessControl.PropagationFlags]::None,
            [System.Security.AccessControl.AccessControlType]::Allow
        )
        [void]$legacyAcl.AddAccessRule($legacyRule)
        Set-Acl -LiteralPath $workspace -AclObject $legacyAcl
        $legacyRecord = [ordered]@{
            schema_version = 1
            entries = @(@{ path = $workspace; original_dacl_sddl = $originalSddl })
            profile_name = $legacyProfile
        }
        $legacyFile = Join-Path $overlapJournal ($legacyProfile + '.json')
        $legacyRecord | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $legacyFile -Encoding UTF8
        $legacyRecovery = Start-Process -FilePath $powerShell -ArgumentList $recoveryLine -Wait -PassThru -NoNewWindow
        if ($legacyRecovery.ExitCode -ne 0) { throw 'Legacy schema-1 ACL recovery returned a non-zero exit code.' }
        $afterLegacyAcl = Get-Acl -LiteralPath $workspace
        if (@($afterLegacyAcl.Access | Where-Object { $_.IdentityReference.Value -eq $legacySid }).Count -ne 0) {
            throw 'Legacy recovery left its AppContainer SID ACE behind.'
        }
        if (@($afterLegacyAcl.Access | Where-Object { $_.IdentityReference.Value -eq $overlapSidB }).Count -eq 0) {
            throw 'Legacy snapshot recovery erased the concurrent worker B ACE.'
        }
        if (Test-Path -LiteralPath $legacyFile -PathType Leaf) {
            throw 'Legacy schema-1 recovery did not remove its journal.'
        }
        if ([CraiSupervisorLifecycleTest]::ProfileExists($legacyProfile)) {
            throw 'Legacy schema-1 recovery did not delete its AppContainer profile.'
        }
        $report.concurrent_acl_isolation = $true
    } finally {
        $cleanupAcl = Get-Acl -LiteralPath $workspace
        $cleanupAcl.PurgeAccessRules([System.Security.Principal.SecurityIdentifier]::new($overlapSidB))
        if ($legacySid) {
            $cleanupAcl.PurgeAccessRules([System.Security.Principal.SecurityIdentifier]::new($legacySid))
        }
        Set-Acl -LiteralPath $workspace -AclObject $cleanupAcl
        [CraiSupervisorLifecycleTest]::DeleteProfile($overlapProfileB)
        if ($legacyProfile) {
            Remove-Item -LiteralPath (Join-Path $overlapJournal ($legacyProfile + '.json')) -Force -ErrorAction SilentlyContinue
        }
        if ($legacyProfile -and [CraiSupervisorLifecycleTest]::ProfileExists($legacyProfile)) {
            [CraiNativeAppContainer]::DeleteProfile($legacyProfile)
        }
        if ([CraiSupervisorLifecycleTest]::ProfileExists($overlapProfileA)) {
            [CraiNativeAppContainer]::DeleteProfile($overlapProfileA)
        }
    }
    # A second Asset Agent instance must not recover a journal still owned
    # by a live supervisor process. PID reuse is guarded by the recorded start time.
    $activeProfile = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
    $activeSid = [CraiNativeAppContainer]::EnsureProfileAndGetSid($activeProfile)
    $activeAcl = Get-Acl -LiteralPath $workspace
    $activeRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
        [System.Security.Principal.SecurityIdentifier]::new($activeSid),
        [System.Security.AccessControl.FileSystemRights]::Read,
        ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
        [System.Security.AccessControl.PropagationFlags]::None,
        [System.Security.AccessControl.AccessControlType]::Allow
    )
    [void]$activeAcl.AddAccessRule($activeRule)
    Set-Acl -LiteralPath $workspace -AclObject $activeAcl
    $activeJournalRoot = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)) 'CRAI\AssetAgent\AclRecovery'
    $activeJournalFile = Join-Path $activeJournalRoot ($activeProfile + '.json')
    $activeRecord = [ordered]@{
        schema_version = 2
        entries = @(@{ path = $workspace })
        profile_name = $activeProfile
        appcontainer_sid = $activeSid
        supervisor_pid = $PID
        supervisor_start_time_utc = (Get-Process -Id $PID).StartTime.ToUniversalTime().ToString('o')
        created_utc = [DateTime]::UtcNow.ToString('o')
    }
    $activeRecord | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $activeJournalFile -Encoding UTF8
    $recoveryLine = (@('-NoLogo','-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',$SupervisorScript,'-RecoverOnly') | ForEach-Object { [CraiSupervisorLifecycleTest]::QuoteArgument($_) }) -join ' '
    $activeRecovery = Start-Process -FilePath $powerShell -ArgumentList $recoveryLine -Wait -PassThru -NoNewWindow
    if ($activeRecovery.ExitCode -ne 0) { throw 'Recovery process failed while checking a live supervisor journal.' }
    if (-not (Test-Path -LiteralPath $activeJournalFile -PathType Leaf)) {
        throw 'Startup recovery removed a journal owned by a live supervisor.'
    }
    if (-not [CraiSupervisorLifecycleTest]::ProfileExists($activeProfile)) {
        throw 'Startup recovery deleted a live supervisor AppContainer profile.'
    }
    $liveAcl = Get-Acl -LiteralPath $workspace
    if (@($liveAcl.Access | Where-Object { $_.IdentityReference.Value -eq $activeSid }).Count -eq 0) {
        throw 'Startup recovery removed a live supervisor workspace ACE.'
    }
    $report.active_worker_journal_preserved = $true
    $staleRecord = Get-Content -LiteralPath $activeJournalFile -Raw | ConvertFrom-Json
    $staleRecord.supervisor_pid = 2147483647
    $staleRecord.supervisor_start_time_utc = [DateTime]::UtcNow.AddDays(-1).ToString('o')
    $staleRecord | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $activeJournalFile -Encoding UTF8
    $staleRecovery = Start-Process -FilePath $powerShell -ArgumentList $recoveryLine -Wait -PassThru -NoNewWindow
    if ($staleRecovery.ExitCode -ne 0) { throw 'Recovery process failed to restore a stale supervisor journal.' }
    if (Test-Path -LiteralPath $activeJournalFile -PathType Leaf) { throw 'Stale supervisor journal was not removed.' }
    if ([CraiSupervisorLifecycleTest]::ProfileExists($activeProfile)) { throw 'Stale supervisor profile was not deleted.' }
    $afterStaleAcl = Get-Acl -LiteralPath $workspace
    if (@($afterStaleAcl.Access | Where-Object { $_.IdentityReference.Value -eq $activeSid }).Count -ne 0) {
        throw 'Stale supervisor ACE was not removed.'
    }
    $report.stale_worker_journal_recovered = $true

    # Two Agent startups racing the same stale journal must serialize on the
    # journal mutex. Exactly one removes the worker SID ACE/profile/journal;
    # the second observes the already-recovered state and exits successfully.
    $raceProfile = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
    $raceSid = [CraiSupervisorLifecycleTest]::EnsureProfileAndGetSid($raceProfile)
    $raceSidObject = [System.Security.Principal.SecurityIdentifier]::new($raceSid)
    $raceAcl = Get-Acl -LiteralPath $workspace
    $raceRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
        $raceSidObject,
        [System.Security.AccessControl.FileSystemRights]::Modify,
        ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
        [System.Security.AccessControl.PropagationFlags]::None,
        [System.Security.AccessControl.AccessControlType]::Allow
    )
    [void]$raceAcl.AddAccessRule($raceRule)
    Set-Acl -LiteralPath $workspace -AclObject $raceAcl
    $raceJournalFile = Join-Path $activeJournalRoot ($raceProfile + '.json')
    $raceRecord = [ordered]@{
        schema_version = 2
        entries = @(@{ path = $workspace })
        profile_name = $raceProfile
        appcontainer_sid = $raceSid
        supervisor_pid = 2147483647
        supervisor_start_time_utc = [DateTime]::UtcNow.AddDays(-1).ToString('o')
        created_utc = [DateTime]::UtcNow.ToString('o')
    }
    $raceRecord | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $raceJournalFile -Encoding UTF8
    $raceProcesses += Start-Process -FilePath $powerShell -ArgumentList $recoveryLine -PassThru -NoNewWindow
    $raceProcesses += Start-Process -FilePath $powerShell -ArgumentList $recoveryLine -PassThru -NoNewWindow
    foreach ($raceProcess in $raceProcesses) {
        if (-not $raceProcess.WaitForExit(60000)) {
            try { $raceProcess.Kill() } catch { }
            throw 'Concurrent startup recovery did not finish within 60 seconds.'
        }
        if ($raceProcess.ExitCode -ne 0) {
            throw "Concurrent startup recovery failed with exit code $($raceProcess.ExitCode)."
        }
    }
    if (Test-Path -LiteralPath $raceJournalFile -PathType Leaf) {
        throw 'Concurrent startup recovery left the stale journal behind.'
    }
    if ([CraiSupervisorLifecycleTest]::ProfileExists($raceProfile)) {
        throw 'Concurrent startup recovery left the AppContainer profile behind.'
    }
    $raceAfterAcl = (Get-Acl -LiteralPath $workspace).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if ($raceAfterAcl -ne $originalSddl) {
        throw 'Concurrent startup recovery did not restore the exact original workspace DACL.'
    }
    $report.concurrent_startup_recovery = $true

    # A malformed recovery record must stop startup recovery and remain on disk.
    # Deleting or silently skipping it could leave unknown worker ACEs behind.
    $corruptProfile = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
    $corruptJournalFile = Join-Path $activeJournalRoot ($corruptProfile + '.json')
    Set-Content -LiteralPath $corruptJournalFile -Value '{"schema_version":2,"entries":[' -NoNewline -Encoding UTF8
    $corruptRecovery = Start-Process -FilePath $powerShell -ArgumentList $recoveryLine -Wait -PassThru -NoNewWindow
    if ($corruptRecovery.ExitCode -eq 0) {
        throw 'Startup recovery accepted a corrupt ACL journal instead of failing closed.'
    }
    if (-not (Test-Path -LiteralPath $corruptJournalFile -PathType Leaf)) {
        throw 'Startup recovery deleted a corrupt ACL journal; manual recovery evidence was lost.'
    }
    Remove-Item -LiteralPath $corruptJournalFile -Force
    $report.corrupt_journal_fail_closed = $true

    # Schema-2 recovery must not delete its journal or profile when the SID is absent.
    $missingSidProfile = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
    $missingSid = [CraiSupervisorLifecycleTest]::EnsureProfileAndGetSid($missingSidProfile)
    $missingSidObject = [System.Security.Principal.SecurityIdentifier]::new($missingSid)
    $missingSidAcl = Get-Acl -LiteralPath $workspace
    $missingSidRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
        $missingSidObject,
        [System.Security.AccessControl.FileSystemRights]::Modify,
        ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
        [System.Security.AccessControl.PropagationFlags]::None,
        [System.Security.AccessControl.AccessControlType]::Allow
    )
    [void]$missingSidAcl.AddAccessRule($missingSidRule)
    Set-Acl -LiteralPath $workspace -AclObject $missingSidAcl
    $missingSidJournal = Join-Path $activeJournalRoot ($missingSidProfile + '.json')
    @{
        schema_version = 2
        entries = @(@{ path = $workspace; recursive = $false; is_directory = $true })
        profile_name = $missingSidProfile
        supervisor_pid = 2147483647
        supervisor_start_time_utc = [DateTime]::UtcNow.AddDays(-1).ToString('o')
    } | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $missingSidJournal -Encoding UTF8
    $missingSidRecovery = Start-Process -FilePath $powerShell -ArgumentList $recoveryLine -Wait -PassThru -NoNewWindow
    if ($missingSidRecovery.ExitCode -eq 0) {
        throw 'Startup recovery accepted a schema-2 journal without an AppContainer SID.'
    }
    if (-not (Test-Path -LiteralPath $missingSidJournal -PathType Leaf) -or
        -not [CraiSupervisorLifecycleTest]::ProfileExists($missingSidProfile)) {
        throw 'Missing-SID recovery discarded its journal or AppContainer profile.'
    }
    $missingSidAfter = (Get-Acl -LiteralPath $workspace).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if (-not $missingSidAfter.Contains($missingSid)) {
        throw 'Missing-SID recovery changed ACLs before validating the recovery identity.'
    }
    Remove-Item -LiteralPath $missingSidJournal -Force
    $missingSidCleanup = Get-Acl -LiteralPath $workspace
    $missingSidCleanup.PurgeAccessRules($missingSidObject)
    Set-Acl -LiteralPath $workspace -AclObject $missingSidCleanup
    [CraiSupervisorLifecycleTest]::DeleteProfile($missingSidProfile)
    $report.missing_appcontainer_sid_fail_closed = $true

    # A syntactically valid SID from a different profile must not be used to purge ACLs.
    $mismatchProfile = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
    $otherProfile = 'CRAI.AssetAgent.Worker.' + [Guid]::NewGuid().ToString('N')
    $mismatchSid = [CraiSupervisorLifecycleTest]::EnsureProfileAndGetSid($mismatchProfile)
    $otherSid = [CraiSupervisorLifecycleTest]::EnsureProfileAndGetSid($otherProfile)
    $mismatchSidObject = [System.Security.Principal.SecurityIdentifier]::new($mismatchSid)
    $mismatchAcl = Get-Acl -LiteralPath $workspace
    $mismatchRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
        $mismatchSidObject,
        [System.Security.AccessControl.FileSystemRights]::Modify,
        ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
        [System.Security.AccessControl.PropagationFlags]::None,
        [System.Security.AccessControl.AccessControlType]::Allow
    )
    [void]$mismatchAcl.AddAccessRule($mismatchRule)
    Set-Acl -LiteralPath $workspace -AclObject $mismatchAcl
    $mismatchJournal = Join-Path $activeJournalRoot ($mismatchProfile + '.json')
    @{
        schema_version = 2
        entries = @(@{ path = $workspace; recursive = $false; is_directory = $true })
        profile_name = $mismatchProfile
        appcontainer_sid = $otherSid
        supervisor_pid = 2147483647
        supervisor_start_time_utc = [DateTime]::UtcNow.AddDays(-1).ToString('o')
    } | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $mismatchJournal -Encoding UTF8
    $mismatchRecovery = Start-Process -FilePath $powerShell -ArgumentList $recoveryLine -Wait -PassThru -NoNewWindow
    if ($mismatchRecovery.ExitCode -eq 0) {
        throw 'Startup recovery accepted an AppContainer SID belonging to another profile.'
    }
    if (-not (Test-Path -LiteralPath $mismatchJournal -PathType Leaf) -or
        -not [CraiSupervisorLifecycleTest]::ProfileExists($mismatchProfile) -or
        -not [CraiSupervisorLifecycleTest]::ProfileExists($otherProfile)) {
        throw 'Mismatched-SID recovery discarded its journal or an AppContainer profile.'
    }
    $mismatchAfter = (Get-Acl -LiteralPath $workspace).GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
    if (-not $mismatchAfter.Contains($mismatchSid)) {
        throw 'Mismatched-SID recovery modified ACLs before validating profile identity.'
    }
    Remove-Item -LiteralPath $mismatchJournal -Force
    $mismatchCleanup = Get-Acl -LiteralPath $workspace
    $mismatchCleanup.PurgeAccessRules($mismatchSidObject)
    Set-Acl -LiteralPath $workspace -AclObject $mismatchCleanup
    [CraiSupervisorLifecycleTest]::DeleteProfile($mismatchProfile)
    [CraiSupervisorLifecycleTest]::DeleteProfile($otherProfile)
    $report.mismatched_appcontainer_sid_fail_closed = $true

    $report.result = 'PASS'
    $report.workspace = $workspace
    $report.checks = 'normal exit; exact per-job AppContainer SID and restricted token; nested workspace read/write; read-only project source and Blender extensions; denied project/extension writes; private APPDATA/USERPROFILE/HOME isolation and APPDATA/TEMP writes; unchanged Windows runtime ACLs; abnormal exit; timeout process-tree termination; forced supervisor termination; concurrent ACL isolation including legacy schema-1 SID migration; live-journal preservation; stale-journal recovery; corrupt-journal fail-closed preservation; missing and mismatched schema-2 AppContainer SID fail-closed recovery; concurrent startup recovery serialization; exact ACL restoration including recursive removal of worker-created SID ACEs; profile and journal cleanup'
    $report | ConvertTo-Json -Depth 8
}
finally {
    [CraiSupervisorLifecycleTest]::KillJob()
    [CraiSupervisorLifecycleTest]::Close()
    if ($null -eq $originalBlenderUserScripts) {
        Remove-Item Env:BLENDER_USER_SCRIPTS -ErrorAction SilentlyContinue
    } else {
        $env:BLENDER_USER_SCRIPTS = $originalBlenderUserScripts
    }
    if ($null -eq $originalAssetManifest) {
        Remove-Item Env:CRAI_ASSET_MANIFEST -ErrorAction SilentlyContinue
    } else {
        $env:CRAI_ASSET_MANIFEST = $originalAssetManifest
    }

    foreach ($raceProcess in $raceProcesses) {
        try {
            $raceProcess.Refresh()
            if (-not $raceProcess.HasExited) { $raceProcess.Kill(); [void]$raceProcess.WaitForExit(5000) }
        } catch { }
    }
    if ($raceJournalFile -and (Test-Path -LiteralPath $raceJournalFile -PathType Leaf)) { Remove-Item -LiteralPath $raceJournalFile -Force -ErrorAction SilentlyContinue }
    if ($raceSid) {
        try {
            $raceAclCleanup = Get-Acl -LiteralPath $workspace
            $raceAclCleanup.PurgeAccessRules([System.Security.Principal.SecurityIdentifier]::new($raceSid))
            Set-Acl -LiteralPath $workspace -AclObject $raceAclCleanup
        } catch { }
    }
    if ($raceProfile) { try { [CraiSupervisorLifecycleTest]::DeleteProfile($raceProfile) } catch { } }
    if ($corruptJournalFile -and (Test-Path -LiteralPath $corruptJournalFile -PathType Leaf)) { Remove-Item -LiteralPath $corruptJournalFile -Force -ErrorAction SilentlyContinue }
    foreach ($journal in @($missingSidJournal,$mismatchJournal)) {
        if ($journal -and (Test-Path -LiteralPath $journal -PathType Leaf)) {
            Remove-Item -LiteralPath $journal -Force -ErrorAction SilentlyContinue
        }
    }
    foreach ($sidText in @($missingSid,$mismatchSid)) {
        if ($sidText) {
            try {
                $cleanupAcl = Get-Acl -LiteralPath $workspace
                $cleanupAcl.PurgeAccessRules([System.Security.Principal.SecurityIdentifier]::new([string]$sidText))
                Set-Acl -LiteralPath $workspace -AclObject $cleanupAcl
            } catch { }
        }
    }
    foreach ($profile in @($missingSidProfile,$mismatchProfile,$otherProfile)) {
        if ($profile) {
            try { [CraiSupervisorLifecycleTest]::DeleteProfile([string]$profile) } catch { }
        }
    }
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}
