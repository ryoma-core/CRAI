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
    private const int TokenCapabilities = 30;
    private const int TokenAppContainerSid = 31;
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
    private struct SID_AND_ATTRIBUTES
    {
        public IntPtr Sid;
        public uint Attributes;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct TOKEN_GROUPS
    {
        public uint GroupCount;
        public SID_AND_ATTRIBUTES FirstGroup;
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

    [DllImport("userenv.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern int DeriveAppContainerSidFromAppContainerName(string name, out IntPtr sid);
    [DllImport("userenv.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern int CreateAppContainerProfile(string name, string display, string description,
        IntPtr capabilities, uint count, out IntPtr sid);
    [DllImport("userenv.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern int DeleteAppContainerProfile(string name);
    [DllImport("userenv.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern int GetAppContainerFolderPath(string appContainerSid, out IntPtr path);
    [DllImport("ole32.dll")]
    private static extern void CoTaskMemFree(IntPtr memory);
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
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern bool CreateProcessW(string application, StringBuilder commandLine,
        IntPtr processAttributes, IntPtr threadAttributes, bool inheritHandles, uint flags,
        IntPtr environment, string currentDirectory, ref STARTUPINFOEX startup, out PROCESS_INFORMATION process);
    [DllImport("advapi32.dll", SetLastError=true)]
    private static extern bool OpenProcessToken(IntPtr process, int access, out IntPtr token);
    [DllImport("advapi32.dll", SetLastError=true)]
    private static extern bool GetTokenInformation(IntPtr token, int infoClass, out int value, int length, out int returned);
    [DllImport("advapi32.dll", SetLastError=true, ExactSpelling=true)]
    private static extern bool GetTokenInformation(IntPtr token, int infoClass, IntPtr value, int length, out int returned);
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode, ExactSpelling=true)]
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
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode, ExactSpelling=true)]
    private static extern IntPtr CreateFileW(string name, uint desiredAccess, uint shareMode,
        IntPtr securityAttributes, uint creationDisposition, uint flagsAndAttributes, IntPtr templateFile);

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

    private static IntPtr GetStandardHandle(int handleId, uint access, List<IntPtr> ownedHandles)
    {
        IntPtr handle = GetStdHandle(handleId);
        if (handle == IntPtr.Zero || handle == new IntPtr(-1))
        {
            handle = CreateFileW("NUL", access, 0x00000003, IntPtr.Zero, 3, 0x00000080, IntPtr.Zero);
            if (handle == IntPtr.Zero || handle == new IntPtr(-1))
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Unable to create a NUL standard handle for the AppContainer worker.");
            ownedHandles.Add(handle);
        }
        return handle;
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

    private static string[] GetTokenCapabilitySids(IntPtr token)
    {
        int required = 0;
        bool queried = GetTokenInformation(token, TokenCapabilities, IntPtr.Zero, 0, out required);
        int queryError = Marshal.GetLastWin32Error();
        if (!queried && queryError != 122)
            throw new Win32Exception(queryError, "Unable to query AppContainer token capabilities.");
        if (required < sizeof(uint))
            throw new InvalidOperationException("AppContainer token capability information is truncated.");

        IntPtr buffer = Marshal.AllocHGlobal(required);
        try
        {
            int returned;
            if (!GetTokenInformation(token, TokenCapabilities, buffer, required, out returned))
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Unable to read AppContainer token capabilities.");
            if (returned < sizeof(uint))
                throw new InvalidOperationException("AppContainer token capability information is truncated.");

            int count = Marshal.ReadInt32(buffer);
            int firstGroupOffset = Marshal.OffsetOf(typeof(TOKEN_GROUPS), "FirstGroup").ToInt32();
            int stride = Marshal.SizeOf(typeof(SID_AND_ATTRIBUTES));
            if (count < 0 || count > 1024 || (count > 0 && firstGroupOffset + (long)count * stride > returned))
                throw new InvalidOperationException("AppContainer token capability group count is invalid.");

            string[] result = new string[count];
            for (int index = 0; index < count; index++)
            {
                IntPtr sid = Marshal.ReadIntPtr(buffer, firstGroupOffset + index * stride);
                if (sid == IntPtr.Zero)
                    throw new InvalidOperationException("AppContainer token contains a null capability SID.");
                result[index] = SidToString(sid);
            }
            return result;
        }
        finally
        {
            Marshal.FreeHGlobal(buffer);
        }
    }

    [DllImport("advapi32.dll", EntryPoint="ConvertSidToStringSidW", SetLastError=true, ExactSpelling=true)]
    private static extern bool ConvertSidToStringSid(IntPtr sid, out IntPtr stringSid);

    public static void DeleteProfile(string name)
    {
        int hr = DeleteAppContainerProfile(name);
        uint result = unchecked((uint)hr);
        if (hr != 0 && result != 0x80070002 && result != 0x80070003 && result != 0x80070490)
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

    private static IntPtr BuildWorkerEnvironment(string localAppData, string tempDirectory, string workerDirectory)
    {
        string[] allowed = new string[] {
            "SystemRoot", "WINDIR",
            "PROCESSOR_ARCHITECTURE", "PROCESSOR_LEVEL", "PROCESSOR_REVISION",
            "NUMBER_OF_PROCESSORS", "OS",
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
        string system32 = Environment.SystemDirectory;
        if (String.IsNullOrWhiteSpace(system32) || !System.IO.Directory.Exists(system32))
            throw new InvalidOperationException("The Windows system directory is unavailable for the worker environment.");
        system32 = System.IO.Path.GetFullPath(system32);
        string systemRoot = System.IO.Directory.GetParent(system32).FullName;
        List<string> pathEntries = new List<string>();
        if (String.IsNullOrWhiteSpace(workerDirectory))
            throw new InvalidOperationException("The worker executable directory is required for the bounded PATH.");
        string fullWorkerDirectory = System.IO.Path.GetFullPath(workerDirectory);
        if (fullWorkerDirectory.IndexOf(';') >= 0)
            throw new InvalidOperationException("The worker executable directory cannot contain PATH separators.");
        pathEntries.Add(fullWorkerDirectory);
        pathEntries.Add(system32);
        values["SystemRoot"] = systemRoot;
        values["WINDIR"] = systemRoot;
        values["SystemDrive"] = System.IO.Path.GetPathRoot(systemRoot).TrimEnd('\\');
        values["PATH"] = String.Join(";", pathEntries.ToArray());
        values["COMSPEC"] = System.IO.Path.Combine(system32, "cmd.exe");
        values["PATHEXT"] = ".COM;.EXE;.BAT;.CMD";
        string roamingAppData = System.IO.Path.Combine(localAppData, "Roaming");
        System.IO.Directory.CreateDirectory(roamingAppData);
        string profileDrive = System.IO.Path.GetPathRoot(localAppData);
        values["APPDATA"] = roamingAppData;
        values["USERPROFILE"] = localAppData;
        values["HOME"] = localAppData;
        if (!String.IsNullOrEmpty(profileDrive))
        {
            values["HOMEDRIVE"] = profileDrive.TrimEnd('\\');
            values["HOMEPATH"] = localAppData.Substring(profileDrive.Length - 1);
        }
        values["LOCALAPPDATA"] = localAppData;
        values["TEMP"] = tempDirectory;
        values["TMP"] = tempDirectory;
        StringBuilder block = new StringBuilder();
        foreach (KeyValuePair<string, string> entry in values)
            block.Append(entry.Key).Append('=').Append(entry.Value).Append('\0');
        block.Append('\0');
        return Marshal.StringToHGlobalUni(block.ToString());
    }
    public static int RunWorker(string profileName, string executable, string[] arguments,
        string workingDirectory, int timeoutSeconds)
    {
        IntPtr sid = IntPtr.Zero, attributes = IntPtr.Zero, security = IntPtr.Zero, token = IntPtr.Zero, tokenAppContainerInfo = IntPtr.Zero, inheritedHandles = IntPtr.Zero, environment = IntPtr.Zero, workerJob = IntPtr.Zero, appContainerFolder = IntPtr.Zero;
        List<IntPtr> ownedStandardHandles = new List<IntPtr>();
        PROCESS_INFORMATION process = new PROCESS_INFORMATION();
        bool resumed = false;
        try
        {
            int hr = DeriveAppContainerSidFromAppContainerName(profileName, out sid);
            if (hr != 0) Marshal.ThrowExceptionForHR(hr);
            hr = GetAppContainerFolderPath(SidToString(sid), out appContainerFolder);
            if (hr != 0) Marshal.ThrowExceptionForHR(hr);
            if (appContainerFolder == IntPtr.Zero)
                throw new InvalidOperationException("GetAppContainerFolderPath returned a null path.");
            string localAppData = Marshal.PtrToStringUni(appContainerFolder);
            string tempDirectory = System.IO.Path.Combine(localAppData, "Temp");
            // Keep transient Blender files inside the AppContainer's private data
            // root rather than redirecting TEMP/TMP into the shared workspace.
            System.IO.Directory.CreateDirectory(tempDirectory);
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

            IntPtr stdin = GetStandardHandle(-10, 0x80000000, ownedStandardHandles);
            IntPtr stdout = GetStandardHandle(-11, 0x40000000, ownedStandardHandles);
            IntPtr stderr = GetStandardHandle(-12, 0x40000000, ownedStandardHandles);
            List<IntPtr> handles = new List<IntPtr>();
            foreach (IntPtr handle in new IntPtr[] { stdin, stdout, stderr })
            {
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
            environment = BuildWorkerEnvironment(localAppData, tempDirectory, System.IO.Path.GetDirectoryName(executable));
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
            tokenAppContainerInfo = Marshal.AllocHGlobal(IntPtr.Size);
            if (!GetTokenInformation(token, TokenAppContainerSid, tokenAppContainerInfo, IntPtr.Size, out returned) ||
                returned < IntPtr.Size)
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Unable to query the worker AppContainer SID.");
            IntPtr actualAppContainerSid = Marshal.ReadIntPtr(tokenAppContainerInfo);
            if (actualAppContainerSid == IntPtr.Zero ||
                !String.Equals(SidToString(actualAppContainerSid), packageSidText, StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException("Created worker token does not contain the expected per-job AppContainer SID.");

            // Network access is not part of the Asset Worker contract. Verify the
            // actual token rather than trusting the SECURITY_CAPABILITIES input.
            string[] capabilities = GetTokenCapabilitySids(token);
            string[] forbiddenNetworkCapabilities = new string[] {
                "S-1-15-3-1", // internetClient
                "S-1-15-3-2", // internetClientServer
                "S-1-15-3-3"  // privateNetworkClientServer
            };
            foreach (string capability in capabilities)
                foreach (string forbidden in forbiddenNetworkCapabilities)
                    if (String.Equals(capability, forbidden, StringComparison.OrdinalIgnoreCase))
                        throw new InvalidOperationException("AppContainer worker unexpectedly has network capability " + capability + ".");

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

            uint previousSuspendCount = ResumeThread(process.hThread);
            if (previousSuspendCount == 0xffffffff)
                throw new Win32Exception(Marshal.GetLastWin32Error());
            if (previousSuspendCount != 1)
                throw new InvalidOperationException("Worker primary thread did not have the expected single CREATE_SUSPENDED count.");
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
            if (tokenAppContainerInfo != IntPtr.Zero) Marshal.FreeHGlobal(tokenAppContainerInfo);
            if (workerJob != IntPtr.Zero) CloseHandle(workerJob);
            foreach (IntPtr ownedHandle in ownedStandardHandles) CloseHandle(ownedHandle);
            if (process.hThread != IntPtr.Zero) CloseHandle(process.hThread);
            if (process.hProcess != IntPtr.Zero) CloseHandle(process.hProcess);
            if (attributes != IntPtr.Zero) { DeleteProcThreadAttributeList(attributes); Marshal.FreeHGlobal(attributes); }
            if (security != IntPtr.Zero) Marshal.FreeHGlobal(security);
            if (inheritedHandles != IntPtr.Zero) Marshal.FreeHGlobal(inheritedHandles);
            if (environment != IntPtr.Zero) Marshal.FreeHGlobal(environment);
            if (appContainerFolder != IntPtr.Zero) CoTaskMemFree(appContainerFolder);
            if (sid != IntPtr.Zero) FreeSid(sid);
        }
    }
}
'@

if (-not ('CraiNativeAppContainer' -as [type])) {
    Add-Type -TypeDefinition $nativeSource -Language CSharp
}

function Invoke-WithAclLock([string]$Path, [scriptblock]$Action) {
    $canonical = [IO.Path]::GetFullPath($Path).ToUpperInvariant()
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $digest = [BitConverter]::ToString($sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($canonical))).Replace('-', '')
    } finally {
        $sha.Dispose()
    }
    $mutex = [System.Threading.Mutex]::new($false, "Global\CRAI.AssetAgent.Acl.$digest")
    $acquired = $false
    try {
        try {
            $acquired = $mutex.WaitOne([TimeSpan]::FromSeconds(30))
        } catch [System.Threading.AbandonedMutexException] {
            $acquired = $true
        }
        if (-not $acquired) { throw "Timed out waiting for the per-directory ACL lock: $Path" }
        & $Action
    } finally {
        if ($acquired) { $mutex.ReleaseMutex() }
        $mutex.Dispose()
    }
}

function Test-PathWithinRoot([string]$Path, [string]$Root) {
    $candidate = [IO.Path]::GetFullPath($Path).TrimEnd('\')
    $rootPath = [IO.Path]::GetFullPath($Root).TrimEnd('\')
    if ($candidate.Equals($rootPath, [StringComparison]::OrdinalIgnoreCase)) { return $true }
    return $candidate.StartsWith($rootPath + '\', [StringComparison]::OrdinalIgnoreCase)
}

function Assert-AllApplicationPackagesReadExecute([string]$Path) {
    $acl = Get-Acl -LiteralPath $Path
    $item = Get-Item -LiteralPath $Path -Force
    $allPackagesSid = 'S-1-15-2-1'
    $required = [System.Security.AccessControl.FileSystemRights]::ReadAndExecute
    $requiredInheritance = ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit)
    $allowed = $false
    $denied = $false
    foreach ($rule in $acl.Access) {
        try {
            $sid = $rule.IdentityReference.Translate([System.Security.Principal.SecurityIdentifier]).Value
        } catch {
            continue
        }
        if ($sid -ne $allPackagesSid) { continue }
        $granted = [System.Security.AccessControl.FileSystemRights]$rule.FileSystemRights
        if ($rule.AccessControlType -eq [System.Security.AccessControl.AccessControlType]::Deny -and
            ($granted -band $required) -ne 0) {
            $denied = $true
        }
        if ($rule.AccessControlType -eq [System.Security.AccessControl.AccessControlType]::Allow -and
            ($granted -band $required) -eq $required) {
            if ($item.PSIsContainer -and
                ($rule.InheritanceFlags -band $requiredInheritance) -ne $requiredInheritance) {
                continue
            }
            if (($rule.PropagationFlags -band [System.Security.AccessControl.PropagationFlags]::InheritOnly) -ne 0) {
                continue
            }
            $allowed = $true
        }
    }
    if ($allowed -and -not $denied) { return }
    throw "Blender runtime path must grant inheritable ALL APPLICATION PACKAGES read/execute access: $Path"
}

function Restore-Journal([string]$journalFile, [switch]$FromStartup) {
    Invoke-WithAclLock $journalFile {
        if (-not (Test-Path -LiteralPath $journalFile -PathType Leaf)) { return }
        $record = Get-Content -LiteralPath $journalFile -Raw | ConvertFrom-Json
        if ($record.schema_version -notin @(1, 2) -or -not $record.entries -or
            $record.profile_name -notmatch '^CRAI\.AssetAgent\.Worker\.[a-f0-9]{32}$') {
            throw "Invalid ACL recovery journal: $journalFile"
        }
    
        if ($FromStartup -and $record.schema_version -eq 1) {
            # Schema-1 journals predate supervisor PID/start-time tracking. Avoid
            # recovering one while its legacy PowerShell supervisor is still alive.
            try {
                $legacyOwner = Get-CimInstance -ClassName Win32_Process -Filter "Name='powershell.exe' OR Name='pwsh.exe'" -ErrorAction Stop |
                    Where-Object { $_.CommandLine -and $_.CommandLine.IndexOf([string]$record.profile_name, [StringComparison]::OrdinalIgnoreCase) -ge 0 } |
                    Select-Object -First 1
                if ($null -ne $legacyOwner) { return $false }
            } catch {
                # If legacy supervisor liveness cannot be checked, leave the
                # journal untouched and retry on a later startup.
                return $false
            }
        }

        if ($FromStartup -and $record.schema_version -eq 2 -and $record.supervisor_pid) {
            $owner = Get-Process -Id ([int]$record.supervisor_pid) -ErrorAction SilentlyContinue
            if ($null -ne $owner) {
                # A live supervisor owns this journal. Do not let another Asset Agent
                # instance tear down its ACLs/profile while its Worker is still active.
                if (-not $record.supervisor_start_time_utc) { return $false }
                try {
                    $actualStart = $owner.StartTime.ToUniversalTime()
                    $journalStart = [DateTime]::Parse(
                        [string]$record.supervisor_start_time_utc,
                        [Globalization.CultureInfo]::InvariantCulture,
                        [Globalization.DateTimeStyles]::RoundtripKind
                    ).ToUniversalTime()
                    if ([Math]::Abs(($actualStart - $journalStart).TotalSeconds) -lt 2) {
                        return $false
                    }
                } catch {
                    # If process identity cannot be verified, fail closed and leave
                    # the journal for a later recovery attempt.
                    return $false
                }
            }
        }
    
        $packageSid = $null
        if ($record.schema_version -eq 2) {
            if ([string]::IsNullOrWhiteSpace([string]$record.appcontainer_sid)) {
                throw "Schema-2 ACL recovery journal is missing its AppContainer SID: $journalFile"
            }
            $packageSid = [System.Security.Principal.SecurityIdentifier]::new([string]$record.appcontainer_sid)
            $expectedSidText = [CraiNativeAppContainer]::GetSidString([string]$record.profile_name)
            $expectedSid = [System.Security.Principal.SecurityIdentifier]::new($expectedSidText)
            if (-not $packageSid.Equals($expectedSid)) {
                throw "ACL recovery journal AppContainer SID does not match its profile name: $journalFile"
            }
        } elseif ($record.schema_version -eq 1) {
            # Legacy journals contain the profile name and a full-DACL snapshot.
            # Derive the unique SID and remove only that ACE; replaying the snapshot
            # could erase another worker's concurrent grant.
            $legacySidText = [CraiNativeAppContainer]::GetSidString([string]$record.profile_name)
            $packageSid = [System.Security.Principal.SecurityIdentifier]::new($legacySidText)
        }
    
        foreach ($entry in @($record.entries)) {
            if (-not $entry.path) {
                throw "Invalid ACL recovery entry in journal: $journalFile"
            }
            if ($record.schema_version -eq 1 -and -not $entry.original_dacl_sddl) {
                throw "Invalid legacy ACL recovery entry in journal: $journalFile"
            }
    
            $target = [IO.Path]::GetFullPath([string]$entry.path)
            Invoke-WithAclLock $target {
                if (Test-Path -LiteralPath $target) {
                    $item = Get-Item -LiteralPath $target -Force
                    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                        throw "ACL recovery target is no longer a safe filesystem object: $target"
                    }
                    if ($record.schema_version -eq 1 -and -not $item.PSIsContainer) {
                        throw "Legacy ACL recovery target is no longer a directory: $target"
                    }
                    if ($record.schema_version -eq 2 -and $null -ne $entry.is_directory -and
                        [bool]$entry.is_directory -ne [bool]$item.PSIsContainer) {
                        throw "ACL recovery target type changed since the journal was written: $target"
                    }
    
                    $acl = Get-Acl -LiteralPath $target
                    if ($null -ne $packageSid) {
                        # Remove only this job's unique AppContainer SID. Legacy
                        # snapshots are retained for schema validation, not replayed:
                        # replacing a whole DACL can erase concurrent worker grants.
                        $acl.PurgeAccessRules($packageSid)
                    }
                    Set-Acl -LiteralPath $target -AclObject $acl
    
                    if ($record.schema_version -eq 2 -and $entry.recursive -and $item.PSIsContainer -and $null -ne $packageSid) {
                        # Also clean files and directories created by the Worker after
                        # the journal was written. They may have inherited the job SID.
                        $pending = [Collections.Generic.Stack[string]]::new()
                        $pending.Push($target)
                        while ($pending.Count -gt 0) {
                            $directory = $pending.Pop()
                            foreach ($child in Get-ChildItem -LiteralPath $directory -Force -ErrorAction Stop) {
                                if (($child.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                                    throw "Refusing to traverse a reparse point during ACL recovery: $($child.FullName)"
                                }
                                Invoke-WithAclLock $child.FullName {
                                    $childAcl = Get-Acl -LiteralPath $child.FullName
                                    $childAcl.PurgeAccessRules($packageSid)
                                    Set-Acl -LiteralPath $child.FullName -AclObject $childAcl
                                }
                                if ($child.PSIsContainer) { $pending.Push($child.FullName) }
                            }
                        }
                    }
                }
            }
        }
    
        # A crash may occur after the profile has already been deleted but before
        # the journal is removed. DeleteProfile treats that state as recovered.
        [CraiNativeAppContainer]::DeleteProfile([string]$record.profile_name)
        Remove-Item -LiteralPath $journalFile -Force
    }
}
if ($RecoverOnly) {
    Get-ChildItem -LiteralPath $journalRoot -Filter '*.json' -File | ForEach-Object { [void](Restore-Journal $_.FullName -FromStartup) }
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
    $manifestPath = [Environment]::GetEnvironmentVariable('CRAI_ASSET_MANIFEST')
    if (-not $manifestPath -or -not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        throw 'The AppContainer supervisor requires the generated asset manifest.'
    }
    $manifestData = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    if (-not $manifestData.asset_project_root) {
        throw 'The asset manifest does not contain asset_project_root.'
    }
    $projectRoot = [IO.Path]::GetFullPath([string]$manifestData.asset_project_root)
    if (-not (Test-Path -LiteralPath $projectRoot -PathType Container)) {
        throw "Asset Project root does not exist: $projectRoot"
    }
    $projectRootItem = Get-Item -LiteralPath $projectRoot -Force
    if (($projectRootItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw 'Asset Project root cannot be a reparse point.'
    }
    if ($workspace.Equals($projectRoot, [StringComparison]::OrdinalIgnoreCase) -or
        -not (Test-PathWithinRoot $workspace $projectRoot)) {
        throw 'The per-job workspace must be a dedicated child directory beneath the Asset Project root.'
    }
    if (-not $accessTargets.Contains($projectRoot)) { $accessTargets[$projectRoot] = 'Read' }

    # Grant explicit read access to the declared source .blend and traversal
    # rights to its parent chain. This also handles protected child DACLs where
    # the project-root inherited read ACE cannot reach the source file.
    $sourceBlendRelative = $null
    if ($null -ne $manifestData.parameters) {
        $sourceBlendRelative = [string]$manifestData.parameters.source_blend
    }
    if (-not [string]::IsNullOrWhiteSpace($sourceBlendRelative)) {
        if ([IO.Path]::IsPathRooted($sourceBlendRelative)) {
            $sourceBlendPath = [IO.Path]::GetFullPath($sourceBlendRelative)
        } else {
            $sourceBlendPath = [IO.Path]::GetFullPath((Join-Path $projectRoot $sourceBlendRelative))
        }
        if (-not (Test-PathWithinRoot $sourceBlendPath $projectRoot)) {
            throw 'The manifest source_blend must resolve inside the registered Asset Project root.'
        }
        if (-not [IO.Path]::GetExtension($sourceBlendPath).Equals('.blend', [StringComparison]::OrdinalIgnoreCase) -or
            -not (Test-Path -LiteralPath $sourceBlendPath -PathType Leaf)) {
            throw "The manifest source_blend is not a valid project-local .blend file: $sourceBlendRelative"
        }
        $sourceBlendItem = Get-Item -LiteralPath $sourceBlendPath -Force
        if (($sourceBlendItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw 'The manifest source_blend cannot be a reparse point.'
        }
        if (-not $accessTargets.Contains($sourceBlendPath)) { $accessTargets[$sourceBlendPath] = 'Read' }
        $sourceParent = [IO.Path]::GetFullPath((Split-Path -Parent $sourceBlendPath))
        while ($sourceParent -and (Test-PathWithinRoot $sourceParent $projectRoot)) {
            $parentItem = Get-Item -LiteralPath $sourceParent -Force
            if (-not $parentItem.PSIsContainer -or
                ($parentItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "The source_blend parent path is not a safe directory: $sourceParent"
            }
            if (-not $accessTargets.Contains($sourceParent)) { $accessTargets[$sourceParent] = 'ReadDirectory' }
            if ($sourceParent.Equals($projectRoot, [StringComparison]::OrdinalIgnoreCase)) { break }
            $nextParent = [IO.Path]::GetFullPath((Split-Path -Parent $sourceParent))
            if ($nextParent.Equals($sourceParent, [StringComparison]::OrdinalIgnoreCase)) { break }
            $sourceParent = $nextParent
        }
    }
    # Existing files do not automatically receive a newly added inherited ACE.
    # Explicitly grant this worker's SID to the current workspace tree, while
    # rejecting reparse points so traversal cannot escape the job directory.
    $pendingWorkspace = [Collections.Generic.Stack[string]]::new()
    $pendingWorkspace.Push($workspace)
    while ($pendingWorkspace.Count -gt 0) {
        $directory = $pendingWorkspace.Pop()
        foreach ($child in Get-ChildItem -LiteralPath $directory -Force -ErrorAction Stop) {
            if (($child.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "Workspace contains a reparse point that cannot be sandboxed: $($child.FullName)"
            }
            $accessTargets[$child.FullName] = 'Modify'
            if ($child.PSIsContainer) { $pendingWorkspace.Push($child.FullName) }
        }
    }
    $readPaths = @()
    $recursiveReadPaths = @()
    $recursiveTargets = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    [void]$recursiveTargets.Add($workspace)
    $configuredReadPaths = [Environment]::GetEnvironmentVariable('CRAI_ASSET_SANDBOX_READ_PATHS')
    if ($configuredReadPaths) {
        $readPaths += $configuredReadPaths.Split([IO.Path]::PathSeparator) | Where-Object { $_ }
    }
    $workerDirectory = [IO.Path]::GetFullPath((Split-Path -Parent $worker))
    $workerItem = Get-Item -LiteralPath $worker -Force
    $workerDirectoryItem = Get-Item -LiteralPath $workerDirectory -Force
    if (($workerItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or
        ($workerDirectoryItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw 'Blender runtime executable/directory cannot be a reparse point.'
    }
    # Windows and Program Files runtime locations normally grant this built-in
    # principal read/execute. Do not rewrite protected installation ACLs per job.
    Assert-AllApplicationPackagesReadExecute $worker
    Assert-AllApplicationPackagesReadExecute $workerDirectory
    $appData = [Environment]::GetFolderPath([Environment+SpecialFolder]::ApplicationData)
    $defaultBlenderUserRoot = Join-Path $appData 'Blender Foundation\Blender'
    if ($appData -and (Test-Path -LiteralPath $defaultBlenderUserRoot -PathType Container)) {
        $readPaths += $defaultBlenderUserRoot
        $recursiveReadPaths += $defaultBlenderUserRoot
    }
    foreach ($variable in @('BLENDER_USER_CONFIG','BLENDER_USER_SCRIPTS','BLENDER_USER_DATAFILES','BLENDER_SYSTEM_SCRIPTS','BLENDER_SYSTEM_DATAFILES')) {
        $configured = [Environment]::GetEnvironmentVariable($variable)
        if ($configured) {
            $readPaths += $configured
            $recursiveReadPaths += $configured
        }
    }
    $readPaths += $projectRoot
    $allowedReadRoots = @($projectRoot, $workerDirectory)
    if ($appData -and (Test-Path -LiteralPath $defaultBlenderUserRoot -PathType Container)) {
        $defaultBlenderUserRoot = [IO.Path]::GetFullPath($defaultBlenderUserRoot)
        $allowedReadRoots += $defaultBlenderUserRoot
    }
    foreach ($variable in @('BLENDER_USER_CONFIG','BLENDER_USER_SCRIPTS','BLENDER_USER_DATAFILES','BLENDER_SYSTEM_SCRIPTS','BLENDER_SYSTEM_DATAFILES')) {
        $configured = [Environment]::GetEnvironmentVariable($variable)
        if (-not $configured) { continue }
        $configuredPath = [IO.Path]::GetFullPath($configured)
        $allowedRoots = if ($variable.StartsWith('BLENDER_USER_', [StringComparison]::Ordinal)) {
            @($projectRoot) + @($allowedReadRoots | Where-Object { $_ -ne $workerDirectory -and $_ -ne $projectRoot })
        } else {
            @($workerDirectory)
        }
        if (-not (@($allowedRoots | Where-Object { Test-PathWithinRoot $configuredPath $_ }).Count -gt 0)) {
            throw "$variable is outside the approved Blender extension roots: $configuredPath"
        }
        $allowedReadRoots += $configuredPath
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
        if (-not (@($allowedReadRoots | Where-Object { Test-PathWithinRoot $resolved $_ }).Count -gt 0)) {
            throw "AppContainer read path is outside the approved project/Blender roots: $resolved"
        }
        if ($resolved.Equals($workerDirectory, [StringComparison]::OrdinalIgnoreCase)) { continue }
        if (-not $accessTargets.Contains($resolved)) { $accessTargets[$resolved] = 'Read' }
    }

    # Blender extensions are existing files, so a directory-only ACE would not
    # authorize their imports. Recursively grant read access on validated
    # extension roots and journal each root for recursive SID cleanup.
    foreach ($readRoot in $recursiveReadPaths) {
        $resolvedRoot = [IO.Path]::GetFullPath([string]$readRoot)
        if (-not $recursiveTargets.Add($resolvedRoot)) { continue }
        if ($resolvedRoot -ne $projectRoot -and $resolvedRoot -ne $workerDirectory) {
            $accessTargets[$resolvedRoot] = 'ReadDirectory'
        }
        $pendingRead = [Collections.Generic.Stack[string]]::new()
        $pendingRead.Push($resolvedRoot)
        while ($pendingRead.Count -gt 0) {
            $directory = $pendingRead.Pop()
            foreach ($child in Get-ChildItem -LiteralPath $directory -Force -ErrorAction Stop) {
                if (($child.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                    throw "Blender extension path contains a reparse point: $($child.FullName)"
                }
                if (-not $accessTargets.Contains($child.FullName)) {
                    if ($child.PSIsContainer) {
                        $accessTargets[$child.FullName] = 'ReadDirectory'
                    } elseif (@('.pyd','.dll','.exe') -contains $child.Extension) {
                        $accessTargets[$child.FullName] = 'ReadAndExecute'
                    } else {
                        $accessTargets[$child.FullName] = 'Read'
                    }
                }
                if ($child.PSIsContainer) { $pendingRead.Push($child.FullName) }
            }
        }
    }

    $entries = @()
    $recursivePrefixes = @($recursiveTargets | ForEach-Object { $_.TrimEnd('\') + '\' })
    foreach ($target in $accessTargets.Keys) {
        $isRecursiveRoot = $recursiveTargets.Contains($target)
        $isRecursiveChild = $false
        foreach ($prefix in $recursivePrefixes) {
            if ($target.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
                $isRecursiveChild = $true
                break
            }
        }
        if ($isRecursiveChild -and -not $isRecursiveRoot) { continue }
        $item = Get-Item -LiteralPath $target -Force
        $entries += [ordered]@{
            path = $target
            is_directory = [bool]$item.PSIsContainer
            recursive = [bool]$isRecursiveRoot
        }
    }
    $journal = [ordered]@{
        schema_version = 2
        entries = $entries
        profile_name = $ProfileName
        appcontainer_sid = $null
        supervisor_pid = $PID
        supervisor_start_time_utc = (Get-Process -Id $PID).StartTime.ToUniversalTime().ToString('o')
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
        Invoke-WithAclLock $target {
            $targetItem = Get-Item -LiteralPath $target -Force
            if (($targetItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "AppContainer ACL target became a reparse point: $target"
            }
            $targetAcl = Get-Acl -LiteralPath $target
            if ($target -eq $projectRoot) {
                # The project root itself needs traverse/list access, while its
                # descendants receive read-only access without execute rights.
                $traverseRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
                    $packageSid,
                    [System.Security.AccessControl.FileSystemRights]::ReadAndExecute,
                    [System.Security.AccessControl.InheritanceFlags]::None,
                    [System.Security.AccessControl.PropagationFlags]::None,
                    [System.Security.AccessControl.AccessControlType]::Allow
                )
                $inheritedReadRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
                    $packageSid,
                    [System.Security.AccessControl.FileSystemRights]::Read,
                    ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
                    [System.Security.AccessControl.PropagationFlags]::None,
                    [System.Security.AccessControl.AccessControlType]::Allow
                )
                [void]$targetAcl.AddAccessRule($traverseRule)
                [void]$targetAcl.AddAccessRule($inheritedReadRule)
            } else {
                $rights = if ($accessTargets[$target] -eq 'Modify') {
                    [System.Security.AccessControl.FileSystemRights]::Modify
                } elseif ($accessTargets[$target] -eq 'ReadAndExecute' -or $accessTargets[$target] -eq 'ReadDirectory') {
                    [System.Security.AccessControl.FileSystemRights]::ReadAndExecute
                } else {
                    [System.Security.AccessControl.FileSystemRights]::Read
                }
                $inheritance = if ($targetItem.PSIsContainer -and $accessTargets[$target] -ne 'ReadDirectory') {
                    [System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit
                } else {
                    [System.Security.AccessControl.InheritanceFlags]::None
                }
                $rule = [System.Security.AccessControl.FileSystemAccessRule]::new(
                    $packageSid,
                    $rights,
                    $inheritance,
                    [System.Security.AccessControl.PropagationFlags]::None,
                    [System.Security.AccessControl.AccessControlType]::Allow
                )
                [void]$targetAcl.AddAccessRule($rule)
            }
            Set-Acl -LiteralPath $target -AclObject $targetAcl
        }
    }

    $exitCode = [CraiNativeAppContainer]::RunWorker($ProfileName, $worker, [string[]]$arguments, $working, $TimeoutSeconds)
}
finally {
    if (Test-Path -LiteralPath $journalFile -PathType Leaf) {
        Restore-Journal $journalFile
    } elseif ($profileCreated) {
        throw "AppContainer ACL recovery journal disappeared; refusing to claim workspace ACL restoration: $journalFile"
    }
}
exit $exitCode
