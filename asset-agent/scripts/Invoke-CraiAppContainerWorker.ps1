[CmdletBinding()]
param(
    [switch]$RecoverOnly,
    [string]$WorkerPath,
    [string]$WorkingDirectory,
    [string]$WorkspacePath,
    [string]$ProfileName,
    [string]$ArgumentsJson = '[]',
    [ValidateRange(1,3600)][int]$TimeoutSeconds = 900
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'The CRAI AppContainer supervisor requires Windows.' }

$localAppData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
if (-not $localAppData) { throw 'Could not resolve the current-user LocalApplicationData folder.' }
$journalRoot = Join-Path $localAppData 'CRAI\AssetAgent\AclRecovery'
New-Item -ItemType Directory -Path $journalRoot -Force | Out-Null
$currentSid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
$journalAcl = New-Object System.Security.AccessControl.DirectorySecurity
$journalAcl.SetAccessRuleProtection($true, $false)
$journalRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
    $currentSid,
    [System.Security.AccessControl.FileSystemRights]::FullControl,
    ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
    [System.Security.AccessControl.PropagationFlags]::None,
    [System.Security.AccessControl.AccessControlType]::Allow
)
[void]$journalAcl.AddAccessRule($journalRule)
Set-Acl -LiteralPath $journalRoot -AclObject $journalAcl

$nativeSource = @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class CraiNativeAppContainer
{
    private const uint EXTENDED_STARTUPINFO_PRESENT = 0x00080000;
    private const uint CREATE_SUSPENDED = 0x00000004;
    private const uint CREATE_NO_WINDOW = 0x08000000;
    private const uint CREATE_UNICODE_ENVIRONMENT = 0x00000400;
    private const int PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES = 0x00020009;
    private const int PROC_THREAD_ATTRIBUTE_HANDLE_LIST = 0x00020002;
    private const uint HANDLE_FLAG_INHERIT = 0x00000001;
    private const int TOKEN_QUERY = 0x0008;
    private const int TokenIsAppContainer = 29;
    private const int TokenIsRestricted = 40;
    private const uint WAIT_OBJECT_0 = 0;
    private const uint WAIT_TIMEOUT = 0x102;
    private const uint INFINITE = 0xffffffff;
    private const uint STARTF_USESTDHANDLES = 0x00000100;

    [StructLayout(LayoutKind.Sequential)]
    private struct STARTUPINFO
    {
        public int cb;
        public IntPtr lpReserved, lpDesktop, lpTitle;
        public uint dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public ushort wShowWindow, cbReserved2;
        public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct STARTUPINFOEX
    {
        public STARTUPINFO StartupInfo;
        public IntPtr lpAttributeList;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct PROCESS_INFORMATION
    {
        public IntPtr hProcess, hThread;
        public uint dwProcessId, dwThreadId;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct SECURITY_CAPABILITIES
    {
        public IntPtr AppContainerSid;
        public IntPtr Capabilities;
        public uint CapabilityCount;
        public uint Reserved;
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
    [StructLayout(LayoutKind.Sequential)]
    private struct BASIC_ACCOUNTING_INFORMATION
    {
        public long totalUserTime, totalKernelTime, thisPeriodTotalUserTime, thisPeriodTotalKernelTime;
        public uint totalPageFaultCount, totalProcesses, activeProcesses, totalTerminatedProcesses;
    }

    [DllImport("userenv.dll", CharSet=CharSet.Unicode)]
    private static extern int DeriveAppContainerSidFromAppContainerName(string name, out IntPtr sid);
    [DllImport("userenv.dll", CharSet=CharSet.Unicode)]
    private static extern int CreateAppContainerProfile(string name, string display, string description,
        IntPtr capabilities, uint count, out IntPtr sid);
    [DllImport("userenv.dll", CharSet=CharSet.Unicode)]
    private static extern int DeleteAppContainerProfile(string name);
    [DllImport("advapi32.dll", SetLastError=true)]
    private static extern IntPtr FreeSid(IntPtr sid);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern IntPtr LocalFree(IntPtr memory);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool InitializeProcThreadAttributeList(IntPtr list, int count, int flags, ref IntPtr size);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool UpdateProcThreadAttribute(IntPtr list, uint flags, IntPtr attribute,
        IntPtr value, IntPtr size, IntPtr previous, IntPtr returned);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern void DeleteProcThreadAttributeList(IntPtr list);
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    private static extern bool CreateProcessW(string application, StringBuilder commandLine,
        IntPtr processAttributes, IntPtr threadAttributes, bool inheritHandles, uint flags,
        IntPtr environment, string currentDirectory, ref STARTUPINFOEX startup, out PROCESS_INFORMATION process);
    [DllImport("advapi32.dll", SetLastError=true)]
    private static extern bool OpenProcessToken(IntPtr process, int access, out IntPtr token);
    [DllImport("advapi32.dll", SetLastError=true)]
    private static extern bool GetTokenInformation(IntPtr token, int infoClass, out int value, int length, out int returned);
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    private static extern IntPtr CreateJobObjectW(IntPtr attributes, string name);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool SetInformationJobObject(IntPtr job, int infoClass, ref EXTENDED_LIMIT info, uint size);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool QueryInformationJobObject(IntPtr job, int infoClass,
        out BASIC_ACCOUNTING_INFORMATION info, uint size, out uint returnLength);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool IsProcessInJob(IntPtr process, IntPtr job, out bool result);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool TerminateJobObject(IntPtr job, uint exitCode);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern uint ResumeThread(IntPtr thread);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool GetExitCodeProcess(IntPtr process, out uint exitCode);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool TerminateProcess(IntPtr process, uint exitCode);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool SetHandleInformation(IntPtr handle, uint mask, uint flags);
    [DllImport("kernel32.dll")]
    private static extern IntPtr GetStdHandle(int handle);

    public static string EnsureProfileAndGetSid(string name)
    {
        IntPtr sid = IntPtr.Zero;
        try
        {
            int hr = CreateAppContainerProfile(name, name, "CRAI per-job asset worker", IntPtr.Zero, 0, out sid);
            if (hr != 0)
            {
                if (unchecked((uint)hr) != 0x800700B7) Marshal.ThrowExceptionForHR(hr);
                hr = DeriveAppContainerSidFromAppContainerName(name, out sid);
                if (hr != 0) Marshal.ThrowExceptionForHR(hr);
            }
            if (sid == IntPtr.Zero) throw new InvalidOperationException("AppContainer SID was null.");
            return SidToString(sid);
        }
        finally
        {
            if (sid != IntPtr.Zero) FreeSid(sid);
        }
    }

    public static string GetSidString(string name)
    {
        IntPtr sid = IntPtr.Zero;
        try
        {
            int hr = DeriveAppContainerSidFromAppContainerName(name, out sid);
            if (hr != 0) Marshal.ThrowExceptionForHR(hr);
            if (sid == IntPtr.Zero) throw new InvalidOperationException("AppContainer SID was null.");
            return SidToString(sid);
        }
        finally
        {
            if (sid != IntPtr.Zero) FreeSid(sid);
        }
    }

    private static string SidToString(IntPtr sid)
    {
        IntPtr text = IntPtr.Zero;
        try
        {
            if (!ConvertSidToStringSid(sid, out text))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            return Marshal.PtrToStringUni(text);
        }
        finally
        {
            if (text != IntPtr.Zero) LocalFree(text);
        }
    }

    [DllImport("advapi32.dll", SetLastError=true)]
    private static extern bool ConvertSidToStringSid(IntPtr sid, out IntPtr stringSid);

    public static void DeleteProfile(string name)
    {
        int hr = DeleteAppContainerProfile(name);
        uint result = unchecked((uint)hr);
        if (hr != 0 && result != 0x80070002 && result != 0x80070490)
            Marshal.ThrowExceptionForHR(hr);
    }

    private static string Quote(string value)
    {
        if (value.Length > 0 && value.IndexOfAny(new char[] {' ', '\t', '\n', '\v', '"'}) < 0) return value;
        StringBuilder result = new StringBuilder("\"");
        int slashes = 0;
        foreach (char c in value)
        {
            if (c == '\\') { slashes++; continue; }
            if (c == '"')
            {
                result.Append('\\', slashes * 2 + 1);
                result.Append('"');
                slashes = 0;
                continue;
            }
            result.Append('\\', slashes);
            slashes = 0;
            result.Append(c);
        }
        result.Append('\\', slashes * 2);
        result.Append('"');
        return result.ToString();
    }

    private static void DrainWorkerJob(IntPtr job)
    {
        bool terminatedForOrphan = false;
        for (int attempt = 0; attempt < 200; attempt++)
        {
            BASIC_ACCOUNTING_INFORMATION accounting;
            uint returned;
            if (!QueryInformationJobObject(job, 1, out accounting,
                (uint)Marshal.SizeOf(typeof(BASIC_ACCOUNTING_INFORMATION)), out returned))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            if (accounting.activeProcesses == 0)
            {
                if (terminatedForOrphan)
                    throw new InvalidOperationException("Worker exited but left descendants running; the per-worker Job Object terminated them.");
                return;
            }
            if (attempt == 99)
            {
                terminatedForOrphan = true;
                if (!TerminateJobObject(job, 125))
                    throw new Win32Exception(Marshal.GetLastWin32Error());
            }
            System.Threading.Thread.Sleep(50);
        }
        throw new TimeoutException("Per-worker Job Object still had active processes after termination.");
    }

    private static IntPtr BuildWorkerEnvironment(string workingDirectory)
    {
        string[] allowed = new string[] {
            "SystemRoot", "WINDIR", "PATH", "COMSPEC", "PATHEXT",
            "PROCESSOR_ARCHITECTURE", "PROCESSOR_LEVEL", "PROCESSOR_REVISION",
            "NUMBER_OF_PROCESSORS", "OS", "PUBLIC", "HOMEDRIVE", "HOMEPATH", "APPDATA",
            "BLENDER_USER_CONFIG", "BLENDER_USER_SCRIPTS", "BLENDER_USER_DATAFILES",
            "BLENDER_SYSTEM_SCRIPTS", "BLENDER_SYSTEM_DATAFILES",
            "CRAI_ASSET_MANIFEST", "CRAI_ASSET_SANDBOX_READ_PATHS"
        };
        SortedDictionary<string, string> values = new SortedDictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        foreach (string name in allowed)
        {
            string value = Environment.GetEnvironmentVariable(name);
            if (!String.IsNullOrEmpty(value)) values[name] = value;
        }
        values["TEMP"] = workingDirectory;
        values["TMP"] = workingDirectory;
        StringBuilder block = new StringBuilder();
        foreach (KeyValuePair<string, string> entry in values)
            block.Append(entry.Key).Append('=').Append(entry.Value).Append('\0');
        block.Append('\0');
        return Marshal.StringToHGlobalUni(block.ToString());
    }

    public static int RunWorker(string profileName, string executable, string[] arguments,
        string workingDirectory, int timeoutSeconds)
    {
        IntPtr sid = IntPtr.Zero, attributes = IntPtr.Zero, security = IntPtr.Zero, token = IntPtr.Zero, inheritedHandles = IntPtr.Zero, environment = IntPtr.Zero, workerJob = IntPtr.Zero;
        PROCESS_INFORMATION process = new PROCESS_INFORMATION();
        bool resumed = false;
        try
        {
            int hr = DeriveAppContainerSidFromAppContainerName(profileName, out sid);
            if (hr != 0) Marshal.ThrowExceptionForHR(hr);
            IntPtr size = IntPtr.Zero;
            InitializeProcThreadAttributeList(IntPtr.Zero, 2, 0, ref size);
            if (size == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
            attributes = Marshal.AllocHGlobal(size);
            if (!InitializeProcThreadAttributeList(attributes, 2, 0, ref size))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            SECURITY_CAPABILITIES caps = new SECURITY_CAPABILITIES {
                AppContainerSid = sid, Capabilities = IntPtr.Zero, CapabilityCount = 0, Reserved = 0
            };
            security = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(SECURITY_CAPABILITIES)));
            Marshal.StructureToPtr(caps, security, false);
            if (!UpdateProcThreadAttribute(attributes, 0,
                new IntPtr(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES), security,
                new IntPtr(Marshal.SizeOf(typeof(SECURITY_CAPABILITIES))), IntPtr.Zero, IntPtr.Zero))
                throw new Win32Exception(Marshal.GetLastWin32Error());

            IntPtr stdin = GetStdHandle(-10);
            IntPtr stdout = GetStdHandle(-11);
            IntPtr stderr = GetStdHandle(-12);
            List<IntPtr> handles = new List<IntPtr>();
            foreach (IntPtr handle in new IntPtr[] { stdin, stdout, stderr })
            {
                if (handle == IntPtr.Zero || handle == new IntPtr(-1))
                    throw new InvalidOperationException("Supervisor standard handles are not inheritable worker handles.");
                if (!SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT))
                    throw new Win32Exception(Marshal.GetLastWin32Error());
                if (!handles.Contains(handle)) handles.Add(handle);
            }
            inheritedHandles = Marshal.AllocHGlobal(IntPtr.Size * handles.Count);
            for (int index = 0; index < handles.Count; index++)
                Marshal.WriteIntPtr(inheritedHandles, index * IntPtr.Size, handles[index]);
            if (!UpdateProcThreadAttribute(attributes, 0,
                new IntPtr(PROC_THREAD_ATTRIBUTE_HANDLE_LIST), inheritedHandles,
                new IntPtr(IntPtr.Size * handles.Count), IntPtr.Zero, IntPtr.Zero))
                throw new Win32Exception(Marshal.GetLastWin32Error());

            StringBuilder commandLine = new StringBuilder(Quote(executable));
            foreach (string argument in arguments) commandLine.Append(' ').Append(Quote(argument));
            STARTUPINFOEX startup = new STARTUPINFOEX();
            startup.StartupInfo.cb = Marshal.SizeOf(typeof(STARTUPINFOEX));
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = stdin;
            startup.StartupInfo.hStdOutput = stdout;
            startup.StartupInfo.hStdError = stderr;
            startup.lpAttributeList = attributes;
            environment = BuildWorkerEnvironment(workingDirectory);
            if (!CreateProcessW(executable, commandLine, IntPtr.Zero, IntPtr.Zero, true,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT, environment, workingDirectory,
                ref startup, out process))
                throw new Win32Exception(Marshal.GetLastWin32Error());

            if (!OpenProcessToken(process.hProcess, TOKEN_QUERY, out token))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            int appContainer, restricted, returned;
            if (!GetTokenInformation(token, TokenIsAppContainer, out appContainer, sizeof(int), out returned) || appContainer != 1)
                throw new InvalidOperationException("Created worker token is not an AppContainer token.");
            if (!GetTokenInformation(token, TokenIsRestricted, out restricted, sizeof(int), out returned) || restricted != 1)
                throw new InvalidOperationException("Created worker token is not a restricted token.");
            workerJob = CreateJobObjectW(IntPtr.Zero, null);
            if (workerJob == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
            EXTENDED_LIMIT workerLimits = new EXTENDED_LIMIT();
            workerLimits.basic.flags = 0x00002000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            if (!SetInformationJobObject(workerJob, 9, ref workerLimits,
                (uint)Marshal.SizeOf(typeof(EXTENDED_LIMIT))))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            if (!AssignProcessToJobObject(workerJob, process.hProcess))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            bool inWorkerJob;
            if (!IsProcessInJob(process.hProcess, workerJob, out inWorkerJob) || !inWorkerJob)
                throw new InvalidOperationException("Created worker is not contained by its per-worker Job Object.");

            if (ResumeThread(process.hThread) == 0xffffffff)
                throw new Win32Exception(Marshal.GetLastWin32Error());
            resumed = true;
            uint wait = WaitForSingleObject(process.hProcess, checked((uint)timeoutSeconds * 1000));
            if (wait == WAIT_TIMEOUT)
            {
                if (!TerminateJobObject(workerJob, 124))
                    throw new Win32Exception(Marshal.GetLastWin32Error());
                WaitForSingleObject(process.hProcess, 5000);
                DrainWorkerJob(workerJob);
                return 124;
            }
            if (wait != WAIT_OBJECT_0) throw new Win32Exception(Marshal.GetLastWin32Error());
            uint exitCode;
            if (!GetExitCodeProcess(process.hProcess, out exitCode))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            DrainWorkerJob(workerJob);
            return unchecked((int)exitCode);
        }
        finally
        {
            if (process.hProcess != IntPtr.Zero && !resumed) TerminateProcess(process.hProcess, 125);
            if (token != IntPtr.Zero) CloseHandle(token);
            if (workerJob != IntPtr.Zero) CloseHandle(workerJob);
            if (process.hThread != IntPtr.Zero) CloseHandle(process.hThread);
            if (process.hProcess != IntPtr.Zero) CloseHandle(process.hProcess);
            if (attributes != IntPtr.Zero) { DeleteProcThreadAttributeList(attributes); Marshal.FreeHGlobal(attributes); }
            if (security != IntPtr.Zero) Marshal.FreeHGlobal(security);
            if (inheritedHandles != IntPtr.Zero) Marshal.FreeHGlobal(inheritedHandles);
            if (environment != IntPtr.Zero) Marshal.FreeHGlobal(environment);
            if (sid != IntPtr.Zero) FreeSid(sid);
        }
    }
}
'@

if (-not ('CraiNativeAppContainer' -as [type])) {
    Add-Type -TypeDefinition $nativeSource -Language CSharp
}

function Restore-Journal([string]$journalFile) {
    $record = Get-Content -LiteralPath $journalFile -Raw | ConvertFrom-Json
    if ($record.schema_version -notin @(1, 2) -or -not $record.entries -or
        $record.profile_name -notmatch '^CRAI\.AssetAgent\.Worker\.[a-f0-9]{32}

if ($RecoverOnly) {
    Get-ChildItem -LiteralPath $journalRoot -Filter '*.json' -File | ForEach-Object { Restore-Journal $_.FullName }
    exit 0
}

if (-not $WorkerPath -or -not $WorkingDirectory -or -not $WorkspacePath -or -not $ProfileName) {
    throw 'WorkerPath, WorkingDirectory, WorkspacePath and ProfileName are required.'
}
$worker = [IO.Path]::GetFullPath($WorkerPath)
$working = [IO.Path]::GetFullPath($WorkingDirectory)
$workspace = [IO.Path]::GetFullPath($WorkspacePath)
if (-not (Test-Path -LiteralPath $worker -PathType Leaf)) { throw "Worker executable not found: $worker" }
if (-not (Test-Path -LiteralPath $working -PathType Container)) { throw "Worker working directory not found: $working" }
if (-not (Test-Path -LiteralPath $workspace -PathType Container)) { throw "Workspace ACL target not found: $workspace" }
if ($ProfileName -notmatch '^CRAI\.AssetAgent\.Worker\.[a-f0-9]{32}$') { throw 'ProfileName must be a CRAI-generated per-job profile identifier.' }
$workspaceItem = Get-Item -LiteralPath $workspace -Force
$workingItem = Get-Item -LiteralPath $working -Force
if (($workspaceItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or ($workingItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
    throw 'Workspace and working directory cannot be reparse points.'
}
if (-not $working.StartsWith($workspace.TrimEnd('\') + '\',[StringComparison]::OrdinalIgnoreCase) -and $working -ne $workspace) {
    throw 'Working directory must be the workspace or a descendant of it.'
}
$arguments = @($ArgumentsJson | ConvertFrom-Json)
if ($arguments | Where-Object { $_ -isnot [string] }) { throw 'Worker arguments must be a JSON array of strings.' }

$journalFile = Join-Path $journalRoot ($ProfileName + '.json')
$profileCreated = $false
$exitCode = 1
try {
    $accessTargets = [ordered]@{}
    $accessTargets[$workspace] = 'Modify'
    $readPaths = @()
    $configuredReadPaths = [Environment]::GetEnvironmentVariable('CRAI_ASSET_SANDBOX_READ_PATHS')
    if ($configuredReadPaths) {
        $readPaths += $configuredReadPaths.Split([IO.Path]::PathSeparator) | Where-Object { $_ }
    }
    $workerDirectory = [IO.Path]::GetFullPath((Split-Path -Parent $worker))
    $readPaths += $workerDirectory
    $appData = [Environment]::GetFolderPath([Environment+SpecialFolder]::ApplicationData)
    $defaultBlenderUserRoot = Join-Path $appData 'Blender Foundation\Blender'
    if ($appData -and (Test-Path -LiteralPath $defaultBlenderUserRoot -PathType Container)) {
        $readPaths += $defaultBlenderUserRoot
    }
    foreach ($variable in @('BLENDER_USER_CONFIG','BLENDER_USER_SCRIPTS','BLENDER_USER_DATAFILES','BLENDER_SYSTEM_SCRIPTS','BLENDER_SYSTEM_DATAFILES')) {
        $configured = [Environment]::GetEnvironmentVariable($variable)
        if ($configured) { $readPaths += $configured }
    }
    foreach ($readPath in $readPaths) {
        $resolved = [IO.Path]::GetFullPath([string]$readPath)
        if (-not (Test-Path -LiteralPath $resolved -PathType Container)) {
            throw "Configured AppContainer read path does not exist: $resolved"
        }
        $item = Get-Item -LiteralPath $resolved -Force
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "AppContainer read path cannot be a reparse point: $resolved"
        }
        if (-not $accessTargets.Contains($resolved)) { $accessTargets[$resolved] = 'ReadAndExecute' }
    }

    $entries = @()
    foreach ($target in $accessTargets.Keys) {
        $entries += [ordered]@{ path = $target }
    }
    $journal = [ordered]@{
        schema_version = 2
        entries = $entries
        profile_name = $ProfileName
        appcontainer_sid = $null
        created_utc = [DateTime]::UtcNow.ToString('o')
    }
    $temporaryJournal = $journalFile + '.tmp'
    $writeJournal = {
        $json = ConvertTo-Json -InputObject $journal -Depth 8
        $bytes = [Text.UTF8Encoding]::new($false).GetBytes($json)
        $stream = [IO.File]::Open($temporaryJournal, [IO.FileMode]::Create, [IO.FileAccess]::Write, [IO.FileShare]::None)
        try {
            $stream.Write($bytes, 0, $bytes.Length)
            $stream.Flush($true)
        } finally {
            $stream.Dispose()
        }
        if (Test-Path -LiteralPath $journalFile -PathType Leaf) {
            [IO.File]::Replace($temporaryJournal, $journalFile, $null)
        } else {
            [IO.File]::Move($temporaryJournal, $journalFile)
        }
    }
    & $writeJournal

    # The durable path journal precedes profile creation. Persist the unique SID
    # before granting its first ACE so recovery can remove only this worker's rules.
    $sidText = [CraiNativeAppContainer]::EnsureProfileAndGetSid($ProfileName)
    $profileCreated = $true
    $journal.appcontainer_sid = $sidText
    & $writeJournal
    $packageSid = [System.Security.Principal.SecurityIdentifier]::new($sidText)

    foreach ($target in $accessTargets.Keys) {
        $targetAcl = Get-Acl -LiteralPath $target
        $rights = if ($accessTargets[$target] -eq 'Modify') {
            [System.Security.AccessControl.FileSystemRights]::Modify
        } elseif ($target -eq $workerDirectory) {
            [System.Security.AccessControl.FileSystemRights]::ReadAndExecute
        } else {
            [System.Security.AccessControl.FileSystemRights]::Read
        }
        $rule = [System.Security.AccessControl.FileSystemAccessRule]::new(
            $packageSid,
            $rights,
            ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
            [System.Security.AccessControl.PropagationFlags]::None,
            [System.Security.AccessControl.AccessControlType]::Allow
        )
        [void]$targetAcl.AddAccessRule($rule)
        Set-Acl -LiteralPath $target -AclObject $targetAcl
    }

    $exitCode = [CraiNativeAppContainer]::RunWorker($ProfileName, $worker, [string[]]$arguments, $working, $TimeoutSeconds)
}
finally {
    if (Test-Path -LiteralPath $journalFile -PathType Leaf) {
        Restore-Journal $journalFile
    } elseif ($profileCreated) {
        [CraiNativeAppContainer]::DeleteProfile($ProfileName)
    }
}
exit $exitCode
) {
        throw "Invalid ACL recovery journal: $journalFile"
    }
    $packageSid = $null
    if ($record.schema_version -eq 2 -and $record.appcontainer_sid) {
        $packageSid = [System.Security.Principal.SecurityIdentifier]::new([string]$record.appcontainer_sid)
    }
    foreach ($entry in @($record.entries)) {
        if (-not $entry.path) {
            throw "Invalid ACL recovery entry in journal: $journalFile"
        }
        if ($record.schema_version -eq 1 -and -not $entry.original_dacl_sddl) {
            throw "Invalid legacy ACL recovery entry in journal: $journalFile"
        }
        $target = [IO.Path]::GetFullPath([string]$entry.path)
        if (Test-Path -LiteralPath $target) {
            $item = Get-Item -LiteralPath $target -Force
            if (-not $item.PSIsContainer -or
                ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "ACL recovery target is no longer a safe directory: $target"
            }
            $acl = Get-Acl -LiteralPath $target
            if ($record.schema_version -eq 1) {
                # Preserve compatibility with journals written by the previous
                # snapshot-based recovery implementation.
                $acl.SetSecurityDescriptorSddlForm(
                    [string]$entry.original_dacl_sddl,
                    [System.Security.AccessControl.AccessControlSections]::Access
                )
            } elseif ($null -ne $packageSid) {
                # Remove only this job's unique AppContainer SID. Replacing the
                # whole DACL can erase another concurrent worker's ACE or replay
                # a stale ACE from its snapshot.
                $acl.PurgeAccessRules($packageSid)
            }
            Set-Acl -LiteralPath $target -AclObject $acl
        }
    }
    [CraiNativeAppContainer]::DeleteProfile([string]$record.profile_name)
    Remove-Item -LiteralPath $journalFile -Force
}

if ($RecoverOnly) {
    Get-ChildItem -LiteralPath $journalRoot -Filter '*.json' -File | ForEach-Object { Restore-Journal $_.FullName }
    exit 0
}

if (-not $WorkerPath -or -not $WorkingDirectory -or -not $WorkspacePath -or -not $ProfileName) {
    throw 'WorkerPath, WorkingDirectory, WorkspacePath and ProfileName are required.'
}
$worker = [IO.Path]::GetFullPath($WorkerPath)
$working = [IO.Path]::GetFullPath($WorkingDirectory)
$workspace = [IO.Path]::GetFullPath($WorkspacePath)
if (-not (Test-Path -LiteralPath $worker -PathType Leaf)) { throw "Worker executable not found: $worker" }
if (-not (Test-Path -LiteralPath $working -PathType Container)) { throw "Worker working directory not found: $working" }
if (-not (Test-Path -LiteralPath $workspace -PathType Container)) { throw "Workspace ACL target not found: $workspace" }
if ($ProfileName -notmatch '^CRAI\.AssetAgent\.Worker\.[a-f0-9]{32}$') { throw 'ProfileName must be a CRAI-generated per-job profile identifier.' }
$workspaceItem = Get-Item -LiteralPath $workspace -Force
$workingItem = Get-Item -LiteralPath $working -Force
if (($workspaceItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or ($workingItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
    throw 'Workspace and working directory cannot be reparse points.'
}
if (-not $working.StartsWith($workspace.TrimEnd('\') + '\',[StringComparison]::OrdinalIgnoreCase) -and $working -ne $workspace) {
    throw 'Working directory must be the workspace or a descendant of it.'
}
$arguments = @($ArgumentsJson | ConvertFrom-Json)
if ($arguments | Where-Object { $_ -isnot [string] }) { throw 'Worker arguments must be a JSON array of strings.' }

$journalFile = Join-Path $journalRoot ($ProfileName + '.json')
$profileCreated = $false
$exitCode = 1
try {
    $accessTargets = [ordered]@{}
    $accessTargets[$workspace] = 'Modify'
    $readPaths = @()
    $configuredReadPaths = [Environment]::GetEnvironmentVariable('CRAI_ASSET_SANDBOX_READ_PATHS')
    if ($configuredReadPaths) {
        $readPaths += $configuredReadPaths.Split([IO.Path]::PathSeparator) | Where-Object { $_ }
    }
    $workerDirectory = [IO.Path]::GetFullPath((Split-Path -Parent $worker))
    $readPaths += $workerDirectory
    $appData = [Environment]::GetFolderPath([Environment+SpecialFolder]::ApplicationData)
    $defaultBlenderUserRoot = Join-Path $appData 'Blender Foundation\Blender'
    if ($appData -and (Test-Path -LiteralPath $defaultBlenderUserRoot -PathType Container)) {
        $readPaths += $defaultBlenderUserRoot
    }
    foreach ($variable in @('BLENDER_USER_CONFIG','BLENDER_USER_SCRIPTS','BLENDER_USER_DATAFILES','BLENDER_SYSTEM_SCRIPTS','BLENDER_SYSTEM_DATAFILES')) {
        $configured = [Environment]::GetEnvironmentVariable($variable)
        if ($configured) { $readPaths += $configured }
    }
    foreach ($readPath in $readPaths) {
        $resolved = [IO.Path]::GetFullPath([string]$readPath)
        if (-not (Test-Path -LiteralPath $resolved -PathType Container)) {
            throw "Configured AppContainer read path does not exist: $resolved"
        }
        $item = Get-Item -LiteralPath $resolved -Force
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "AppContainer read path cannot be a reparse point: $resolved"
        }
        if (-not $accessTargets.Contains($resolved)) { $accessTargets[$resolved] = 'ReadAndExecute' }
    }

    $entries = @()
    foreach ($target in $accessTargets.Keys) {
        $originalAcl = Get-Acl -LiteralPath $target
        $entries += [ordered]@{
            path = $target
            original_dacl_sddl = $originalAcl.GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
        }
    }
    $journal = [ordered]@{
        schema_version = 1
        entries = $entries
        profile_name = $ProfileName
        created_utc = [DateTime]::UtcNow.ToString('o')
    }
    $temporaryJournal = $journalFile + '.tmp'
    $journal | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $temporaryJournal -Encoding UTF8
    Move-Item -LiteralPath $temporaryJournal -Destination $journalFile -Force

    # The durable journal precedes profile creation and every DACL mutation.
    $sidText = [CraiNativeAppContainer]::EnsureProfileAndGetSid($ProfileName)
    $profileCreated = $true
    $packageSid = [System.Security.Principal.SecurityIdentifier]::new($sidText)

    foreach ($target in $accessTargets.Keys) {
        $targetAcl = Get-Acl -LiteralPath $target
        $rights = if ($accessTargets[$target] -eq 'Modify') {
            [System.Security.AccessControl.FileSystemRights]::Modify
        } elseif ($target -eq $workerDirectory) {
            [System.Security.AccessControl.FileSystemRights]::ReadAndExecute
        } else {
            [System.Security.AccessControl.FileSystemRights]::Read
        }
        $rule = [System.Security.AccessControl.FileSystemAccessRule]::new(
            $packageSid,
            $rights,
            ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
            [System.Security.AccessControl.PropagationFlags]::None,
            [System.Security.AccessControl.AccessControlType]::Allow
        )
        [void]$targetAcl.AddAccessRule($rule)
        Set-Acl -LiteralPath $target -AclObject $targetAcl
    }

    $exitCode = [CraiNativeAppContainer]::RunWorker($ProfileName, $worker, [string[]]$arguments, $working, $TimeoutSeconds)
}
finally {
    if (Test-Path -LiteralPath $journalFile -PathType Leaf) {
        Restore-Journal $journalFile
    } elseif ($profileCreated) {
        [CraiNativeAppContainer]::DeleteProfile($ProfileName)
    }
}
exit $exitCode
