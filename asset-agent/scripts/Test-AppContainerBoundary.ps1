[CmdletBinding()]
param(
    [string]$OutputPath
)

$ErrorActionPreference = 'Stop'
if (-not $IsWindows -and $env:OS -ne 'Windows_NT') {
    throw 'This probe requires Windows 10/11.'
}

$source = @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class CraiAppContainerProbe
{
    private const uint EXTENDED_STARTUPINFO_PRESENT = 0x00080000;
    private const uint CREATE_SUSPENDED = 0x00000004;
    private const uint CREATE_NO_WINDOW = 0x08000000;
    private const int PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES = 0x00020009;
    private const int TOKEN_QUERY = 0x0008;
    private const int TokenIsAppContainer = 29;
    private const int TokenIsRestricted = 40;
    private const uint WAIT_OBJECT_0 = 0;
    private const uint WAIT_TIMEOUT = 0x102;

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
    private struct JOB_OBJECT_BASIC_LIMIT_INFORMATION
    {
        public long PerProcessUserTimeLimit;
        public long PerJobUserTimeLimit;
        public uint LimitFlags;
        public UIntPtr MinimumWorkingSetSize;
        public UIntPtr MaximumWorkingSetSize;
        public uint ActiveProcessLimit;
        public UIntPtr Affinity;
        public uint PriorityClass;
        public uint SchedulingClass;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct IO_COUNTERS
    {
        public ulong ReadOperationCount;
        public ulong WriteOperationCount;
        public ulong OtherOperationCount;
        public ulong ReadTransferCount;
        public ulong WriteTransferCount;
        public ulong OtherTransferCount;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION
    {
        public JOB_OBJECT_BASIC_LIMIT_INFORMATION BasicLimitInformation;
        public IO_COUNTERS IoInfo;
        public UIntPtr ProcessMemoryLimit;
        public UIntPtr JobMemoryLimit;
        public UIntPtr PeakProcessMemoryUsed;
        public UIntPtr PeakJobMemoryUsed;
    }

    [DllImport("userenv.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern int CreateAppContainerProfile(
        string pszAppContainerName, string pszDisplayName, string pszDescription,
        IntPtr pCapabilities, uint dwCapabilityCount, out IntPtr ppSid);

    [DllImport("userenv.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern int DeleteAppContainerProfile(string pszAppContainerName);

    [DllImport("userenv.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern int DeriveAppContainerSidFromAppContainerName(
        string pszAppContainerName, out IntPtr ppSid);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern IntPtr FreeSid(IntPtr pSid);

    [DllImport("advapi32.dll", EntryPoint = "ConvertSidToStringSidW", SetLastError = true, ExactSpelling = true)]
    private static extern bool ConvertSidToStringSid(IntPtr pSid, out IntPtr stringSid);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr LocalFree(IntPtr hMem);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool InitializeProcThreadAttributeList(
        IntPtr lpAttributeList, int dwAttributeCount, int dwFlags, ref IntPtr lpSize);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool UpdateProcThreadAttribute(
        IntPtr lpAttributeList, uint dwFlags, IntPtr Attribute, IntPtr lpValue,
        IntPtr cbSize, IntPtr lpPreviousValue, IntPtr lpReturnSize);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern void DeleteProcThreadAttributeList(IntPtr lpAttributeList);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern bool CreateProcessW(
        string lpApplicationName, StringBuilder lpCommandLine,
        IntPtr lpProcessAttributes, IntPtr lpThreadAttributes, bool bInheritHandles,
        uint dwCreationFlags, IntPtr lpEnvironment, string lpCurrentDirectory,
        ref STARTUPINFOEX lpStartupInfo, out PROCESS_INFORMATION lpProcessInformation);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool OpenProcessToken(IntPtr ProcessHandle, int DesiredAccess, out IntPtr TokenHandle);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(
        IntPtr TokenHandle, int TokenInformationClass, out int TokenInformation,
        int TokenInformationLength, out int ReturnLength);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern IntPtr CreateJobObjectW(IntPtr lpJobAttributes, string lpName);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool SetInformationJobObject(IntPtr hJob, int jobObjectInformationClass,
        ref JOBOBJECT_EXTENDED_LIMIT_INFORMATION lpJobObjectInformation, uint cbJobObjectInformationLength);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool AssignProcessToJobObject(IntPtr hJob, IntPtr hProcess);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool IsProcessInJob(IntPtr processHandle, IntPtr jobHandle, out bool result);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool TerminateJobObject(IntPtr hJob, uint uExitCode);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint ResumeThread(IntPtr hThread);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(IntPtr hHandle, uint dwMilliseconds);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetExitCodeProcess(IntPtr hProcess, out uint lpExitCode);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool TerminateProcess(IntPtr hProcess, uint uExitCode);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr hObject);

    public static void DeleteProfile(string appContainerName)
    {
        int hr = DeleteAppContainerProfile(appContainerName);
        uint result = unchecked((uint)hr);
        if (hr != 0 && result != 0x80070002 && result != 0x80070490)
            Marshal.ThrowExceptionForHR(hr);
    }

    public static void EnsureAppContainerProfile(string appContainerName)
    {
        IntPtr sid = IntPtr.Zero;
        try
        {
            int hr = CreateAppContainerProfile(appContainerName, appContainerName,
                "CRAI worker isolation verification profile", IntPtr.Zero, 0, out sid);
            if (hr != 0 && unchecked((uint)hr) != 0x800700B7)
                Marshal.ThrowExceptionForHR(hr);
        }
        finally
        {
            if (sid != IntPtr.Zero) FreeSid(sid);
        }
    }

    public static string GetAppContainerSidString(string appContainerName)
    {
        IntPtr sid = IntPtr.Zero;
        IntPtr stringSid = IntPtr.Zero;
        try
        {
            int hr = DeriveAppContainerSidFromAppContainerName(appContainerName, out sid);
            if (hr != 0) Marshal.ThrowExceptionForHR(hr);
            if (!ConvertSidToStringSid(sid, out stringSid))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            return Marshal.PtrToStringUni(stringSid);
        }
        finally
        {
            if (stringSid != IntPtr.Zero) LocalFree(stringSid);
            if (sid != IntPtr.Zero) FreeSid(sid);
        }
    }

    public static int RunReadProbe(string appContainerName, string commandPath, string commandArguments,
        out bool appContainerTokenVerified, out bool restrictedTokenVerified,
        out bool jobObjectVerified, out bool timedOut)
    {
        appContainerTokenVerified = false;
        restrictedTokenVerified = false;
        jobObjectVerified = false;
        timedOut = false;
        IntPtr sid = IntPtr.Zero;
        IntPtr attributeList = IntPtr.Zero;
        IntPtr securityCapabilities = IntPtr.Zero;
        IntPtr token = IntPtr.Zero;
        IntPtr job = IntPtr.Zero;
        bool resumed = false;
        PROCESS_INFORMATION process = new PROCESS_INFORMATION();

        try
        {
            int hr = CreateAppContainerProfile(appContainerName, appContainerName,
                "CRAI worker isolation verification profile", IntPtr.Zero, 0, out sid);
            if (hr != 0)
            {
                if (unchecked((uint)hr) == 0x800700B7)
                    hr = DeriveAppContainerSidFromAppContainerName(appContainerName, out sid);
                if (hr != 0) Marshal.ThrowExceptionForHR(hr);
            }
            if (sid == IntPtr.Zero) throw new InvalidOperationException("AppContainer SID is null.");

            IntPtr requiredSize = IntPtr.Zero;
            InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref requiredSize);
            if (requiredSize == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());

            attributeList = Marshal.AllocHGlobal(requiredSize);
            if (!InitializeProcThreadAttributeList(attributeList, 1, 0, ref requiredSize))
                throw new Win32Exception(Marshal.GetLastWin32Error());

            SECURITY_CAPABILITIES capabilities = new SECURITY_CAPABILITIES();
            capabilities.AppContainerSid = sid;
            capabilities.Capabilities = IntPtr.Zero;
            capabilities.CapabilityCount = 0;
            capabilities.Reserved = 0;
            securityCapabilities = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(SECURITY_CAPABILITIES)));
            Marshal.StructureToPtr(capabilities, securityCapabilities, false);

            if (!UpdateProcThreadAttribute(attributeList, 0,
                new IntPtr(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES),
                securityCapabilities,
                new IntPtr(Marshal.SizeOf(typeof(SECURITY_CAPABILITIES))),
                IntPtr.Zero, IntPtr.Zero))
                throw new Win32Exception(Marshal.GetLastWin32Error());

            STARTUPINFOEX startup = new STARTUPINFOEX();
            startup.StartupInfo.cb = Marshal.SizeOf(typeof(STARTUPINFOEX));
            startup.lpAttributeList = attributeList;

            string args = "\"" + commandPath + "\" " + commandArguments;
            StringBuilder commandLine = new StringBuilder(args);
            if (!CreateProcessW(commandPath, commandLine, IntPtr.Zero, IntPtr.Zero, false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_NO_WINDOW,
                IntPtr.Zero, Environment.GetFolderPath(Environment.SpecialFolder.System),
                ref startup, out process))
                throw new Win32Exception(Marshal.GetLastWin32Error());

            if (!OpenProcessToken(process.hProcess, TOKEN_QUERY, out token))
                throw new Win32Exception(Marshal.GetLastWin32Error());

            int tokenValue, returned;
            if (!GetTokenInformation(token, TokenIsAppContainer, out tokenValue,
                sizeof(int), out returned))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            appContainerTokenVerified = tokenValue == 1;
            if (!appContainerTokenVerified)
                throw new InvalidOperationException("Child process token is not an AppContainer token.");

            int restrictedValue;
            if (!GetTokenInformation(token, TokenIsRestricted, out restrictedValue,
                sizeof(int), out returned))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            restrictedTokenVerified = restrictedValue == 1;
            if (!restrictedTokenVerified)
                throw new InvalidOperationException("Child process token is not a restricted token.");

            // Configure and assign a finite kill-on-close Job Object while the
            // AppContainer child is still suspended. It must never execute
            // outside the resource/process-tree boundary.
            job = CreateJobObjectW(IntPtr.Zero, null);
            if (job == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = new JOBOBJECT_EXTENDED_LIMIT_INFORMATION();
            limits.BasicLimitInformation.LimitFlags = 0x00002000 | 0x00000008; // KILL_ON_JOB_CLOSE | ACTIVE_PROCESS
            limits.BasicLimitInformation.ActiveProcessLimit = 4;
            if (!SetInformationJobObject(job, 9, ref limits,
                (uint)Marshal.SizeOf(typeof(JOBOBJECT_EXTENDED_LIMIT_INFORMATION))))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            if (!AssignProcessToJobObject(job, process.hProcess))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            bool inExpectedJob;
            if (!IsProcessInJob(process.hProcess, job, out inExpectedJob))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            jobObjectVerified = inExpectedJob;
            if (!jobObjectVerified)
                throw new InvalidOperationException("Child process was not assigned to the configured Job Object.");

            if (ResumeThread(process.hThread) == 0xFFFFFFFF)
                throw new Win32Exception(Marshal.GetLastWin32Error());
            resumed = true;

            uint wait = WaitForSingleObject(process.hProcess, 30000);
            if (wait == WAIT_TIMEOUT)
            {
                timedOut = true;
                TerminateJobObject(job, 124);
                WaitForSingleObject(process.hProcess, 5000);
                return 124;
            }
            if (wait != WAIT_OBJECT_0) throw new Win32Exception(Marshal.GetLastWin32Error());

            uint exitCode;
            if (!GetExitCodeProcess(process.hProcess, out exitCode))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            return unchecked((int)exitCode);
        }
        finally
        {
            if (process.hProcess != IntPtr.Zero && !resumed)
                TerminateProcess(process.hProcess, 125);
            if (job != IntPtr.Zero) CloseHandle(job);
            if (token != IntPtr.Zero) CloseHandle(token);
            if (process.hThread != IntPtr.Zero) CloseHandle(process.hThread);
            if (process.hProcess != IntPtr.Zero) CloseHandle(process.hProcess);
            if (attributeList != IntPtr.Zero)
            {
                DeleteProcThreadAttributeList(attributeList);
                Marshal.FreeHGlobal(attributeList);
            }
            if (securityCapabilities != IntPtr.Zero) Marshal.FreeHGlobal(securityCapabilities);
            if (sid != IntPtr.Zero) FreeSid(sid);
        }
    }
}
'@

$probeRoot = Join-Path $env:TEMP ("crai-appcontainer-probe-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $probeRoot -Force | Out-Null
$filePath = Join-Path $probeRoot 'private-canary.txt'
$profileName = 'CRAI.AssetAgent.Worker.Probe.' + [Guid]::NewGuid().ToString('N')
$profileCreated = $false
$probeTypeLoaded = $false

try {
    $acl = New-Object System.Security.AccessControl.DirectorySecurity
    $acl.SetAccessRuleProtection($true, $false)
    $currentSid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
    $rule = [System.Security.AccessControl.FileSystemAccessRule]::new(
        $currentSid,
        [System.Security.AccessControl.FileSystemRights]::FullControl,
        ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
        [System.Security.AccessControl.PropagationFlags]::None,
        [System.Security.AccessControl.AccessControlType]::Allow
    )
    [void]$acl.AddAccessRule($rule)
    Set-Acl -LiteralPath $probeRoot -AclObject $acl
    # Create the canary only after protecting the directory so its DACL
    # inherits the invoking-user-only grant, not the original temp ACL.
    Set-Content -LiteralPath $filePath -Value 'CRAI_APP_CONTAINER_PRIVATE_CANARY' -NoNewline

    Add-Type -TypeDefinition $source -Language CSharp
    $probeTypeLoaded = $true
    [CraiAppContainerProbe]::EnsureAppContainerProfile($profileName)
    $profileCreated = $true
    $appContainerSid = [CraiAppContainerProbe]::GetAppContainerSidString($profileName)
    $packageSid = [System.Security.Principal.SecurityIdentifier]::new($appContainerSid)
    $allowedRoot = Join-Path $env:TEMP ('crai-appcontainer-allowed-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $allowedRoot -Force | Out-Null
    $allowedAcl = New-Object System.Security.AccessControl.DirectorySecurity
    $allowedAcl.SetAccessRuleProtection($true, $false)
    $userRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
        [System.Security.Principal.WindowsIdentity]::GetCurrent().User,
        [System.Security.AccessControl.FileSystemRights]::FullControl,
        ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
        [System.Security.AccessControl.PropagationFlags]::None,
        [System.Security.AccessControl.AccessControlType]::Allow
    )
    $packageRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
        $packageSid,
        [System.Security.AccessControl.FileSystemRights]::Modify,
        ([System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [System.Security.AccessControl.InheritanceFlags]::ObjectInherit),
        [System.Security.AccessControl.PropagationFlags]::None,
        [System.Security.AccessControl.AccessControlType]::Allow
    )
    [void]$allowedAcl.AddAccessRule($userRule)
    [void]$allowedAcl.AddAccessRule($packageRule)
    Set-Acl -LiteralPath $allowedRoot -AclObject $allowedAcl
    $allowedFile = Join-Path $allowedRoot 'allowed-canary.txt'
    Set-Content -LiteralPath $allowedFile -Value 'CRAI_APP_CONTAINER_ALLOWED_READ' -NoNewline
    $allowedWriteFile = Join-Path $allowedRoot 'worker-write-canary.txt'
    $commandPath = Join-Path $env:WINDIR 'System32\cmd.exe'
    $tokenVerified = $false
    $restrictedTokenVerified = $false
    $jobVerified = $false
    $timedOut = $false
    $exitCode = [CraiAppContainerProbe]::RunReadProbe(
        'CRAI.AssetAgent.Worker.Probe',
        $commandPath,
        ('/d /c type "' + $filePath + '"'),
        [ref]$tokenVerified,
        [ref]$restrictedTokenVerified,
        [ref]$jobVerified,
        [ref]$timedOut
    )

    $readDenied = $exitCode -ne 0 -and -not $timedOut
    $allowedReadTokenVerified = $false
    $allowedReadRestrictedTokenVerified = $false
    $allowedReadJobVerified = $false
    $allowedReadTimedOut = $false
    $allowedReadExitCode = [CraiAppContainerProbe]::RunReadProbe(
        $profileName,
        $commandPath,
        ('/d /c type "' + $allowedFile + '"'),
        [ref]$allowedReadTokenVerified,
        [ref]$allowedReadRestrictedTokenVerified,
        [ref]$allowedReadJobVerified,
        [ref]$allowedReadTimedOut
    )
    $allowedWorkspaceReadSucceeded = $allowedReadTokenVerified -and $allowedReadExitCode -eq 0 -and -not $allowedReadTimedOut
    $writeTokenVerified = $false
    $writeRestrictedTokenVerified = $false
    $writeJobVerified = $false
    $writeTimedOut = $false
    $writeExitCode = [CraiAppContainerProbe]::RunReadProbe(
        $profileName,
        $commandPath,
        ('/d /c echo CRAI_APP_CONTAINER_WRITE_PROBE > "' + $allowedWriteFile + '"'),
        [ref]$writeTokenVerified,
        [ref]$writeRestrictedTokenVerified,
        [ref]$writeJobVerified,
        [ref]$writeTimedOut
    )
    $allowedWriteContents = if (Test-Path -LiteralPath $allowedWriteFile -PathType Leaf) { Get-Content -LiteralPath $allowedWriteFile -Raw } else { '' }
    $allowedWorkspaceWriteSucceeded = $writeTokenVerified -and $writeExitCode -eq 0 -and -not $writeTimedOut -and $allowedWriteContents.Trim() -eq 'CRAI_APP_CONTAINER_WRITE_PROBE'
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    try {
        $port = ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
        $networkScript = 'try { $client = New-Object System.Net.Sockets.TcpClient; $client.Connect(''127.0.0.1'',' + $port + '); $client.Close(); exit 0 } catch { exit 42 }'
        $encodedNetworkScript = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($networkScript))
        $powershellPath = Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\powershell.exe'
        $networkTokenVerified = $false
        $networkRestrictedTokenVerified = $false
        $networkJobVerified = $false
        $networkTimedOut = $false
        $networkExitCode = [CraiAppContainerProbe]::RunReadProbe(
            'CRAI.AssetAgent.Worker.Probe',
            $powershellPath,
            ('-NoLogo -NoProfile -NonInteractive -EncodedCommand ' + $encodedNetworkScript),
            [ref]$networkTokenVerified,
        [ref]$networkRestrictedTokenVerified,
            [ref]$networkJobVerified,
            [ref]$networkTimedOut
        )
        $networkLoopbackDenied = $networkTokenVerified -and $networkExitCode -eq 42 -and -not $networkTimedOut
        $networkProbe = if ($networkLoopbackDenied) { 'LOOPBACK_DENIED' } elseif ($networkTokenVerified -and $networkExitCode -eq 0) { 'LOOPBACK_ALLOWED' } else { 'NOT_VERIFIED' }
    }
    finally {
        $listener.Stop()
    }

    # Prove the host can reach a listener on a non-loopback interface, then
    # verify the AppContainer worker cannot reach that same endpoint without
    # privateNetworkClientServer capability.
    $privateAddress = [Net.Dns]::GetHostAddresses([Net.Dns]::GetHostName()) |
        Where-Object {
            $_.AddressFamily -eq [Net.Sockets.AddressFamily]::InterNetwork -and
            -not [Net.IPAddress]::IsLoopback($_) -and
            -not $_.ToString().StartsWith('169.254.')
        } |
        Select-Object -First 1
    if (-not $privateAddress) {
        throw 'No non-loopback IPv4 interface is available for the AppContainer network boundary probe.'
    }
    $privateListener = [System.Net.Sockets.TcpListener]::new($privateAddress, 0)
    $privateListener.Start()
    $privateNetworkDenied = $false
    $privateNetworkProbe = 'NOT_VERIFIED'
    $privateNetworkExitCode = -1
    $privateNetworkTokenVerified = $false
    $privateNetworkRestrictedTokenVerified = $false
    $privateNetworkJobVerified = $false
    $privateNetworkTimedOut = $false
    try {
        $privatePort = ([System.Net.IPEndPoint]$privateListener.LocalEndpoint).Port
        $baselineClient = [System.Net.Sockets.TcpClient]::new()
        $baselineClient.Connect($privateAddress, $privatePort)
        $baselineAccepted = $privateListener.AcceptTcpClient()
        $baselineAccepted.Close()
        $baselineClient.Close()

        $privateAddressLiteral = ConvertTo-Json -InputObject $privateAddress.ToString() -Compress
        $privateNetworkScript = 'try { $client = New-Object System.Net.Sockets.TcpClient; $client.Connect(' + $privateAddressLiteral + ',' + $privatePort + '); $client.Close(); exit 0 } catch [System.Net.Sockets.SocketException] { exit 42 } catch { exit 43 }'
        $encodedPrivateNetworkScript = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($privateNetworkScript))
        $privateNetworkExitCode = [CraiAppContainerProbe]::RunReadProbe(
            'CRAI.AssetAgent.Worker.Probe',
            $powershellPath,
            ('-NoLogo -NoProfile -NonInteractive -EncodedCommand ' + $encodedPrivateNetworkScript),
            [ref]$privateNetworkTokenVerified,
            [ref]$privateNetworkRestrictedTokenVerified,
            [ref]$privateNetworkJobVerified,
            [ref]$privateNetworkTimedOut
        )
        $privateNetworkDenied = $privateNetworkTokenVerified -and $privateNetworkExitCode -eq 42 -and -not $privateNetworkTimedOut
        $privateNetworkProbe = if ($privateNetworkDenied) { 'PRIVATE_INTERFACE_DENIED' } elseif ($privateNetworkTokenVerified -and $privateNetworkExitCode -eq 0) { 'PRIVATE_INTERFACE_ALLOWED' } else { 'NOT_VERIFIED' }
        if ($privateListener.Pending()) {
            $unexpectedClient = $privateListener.AcceptTcpClient()
            $unexpectedClient.Close()
        }
    }
    finally {
        $privateListener.Stop()
    }

    $report = [ordered]@{
        schema_version = 3
        appcontainer_profile = $profileName
        appcontainer_sid = $appContainerSid
        appcontainer_token_verified = $tokenVerified
        restricted_token_verified = $restrictedTokenVerified
        allowed_read_restricted_token_verified = $allowedReadRestrictedTokenVerified
        allowed_write_restricted_token_verified = $writeRestrictedTokenVerified
        network_restricted_token_verified = $networkRestrictedTokenVerified
        job_object_assigned_before_resume = $jobVerified
        allowed_read_job_object_assigned = $allowedReadJobVerified
        allowed_write_job_object_assigned = $writeJobVerified
        network_probe_job_object_assigned = $networkJobVerified
        allowed_workspace_read_succeeded = $allowedWorkspaceReadSucceeded
        allowed_workspace_write_succeeded = $allowedWorkspaceWriteSucceeded
        capability_count = 0
        private_file_exists_before_launch = (Test-Path -LiteralPath $filePath -PathType Leaf)
        private_file_read_denied = $readDenied
        child_exit_code = $exitCode
        child_timed_out = $timedOut
        network_loopback_probe = $networkProbe
        network_loopback_denied = $networkLoopbackDenied
        network_child_exit_code = $networkExitCode
        network_private_interface_probe = $privateNetworkProbe
        network_private_interface_denied = $privateNetworkDenied
        network_private_interface_child_exit_code = $privateNetworkExitCode
        network_private_interface_token_verified = $privateNetworkTokenVerified
        network_private_interface_restricted_token_verified = $privateNetworkRestrictedTokenVerified
        network_private_interface_job_object_assigned = $privateNetworkJobVerified
        network_isolation = 'LOOPBACK_AND_NON_LOOPBACK_PRIVATE_INTERFACE_PROBES_TOKEN_NETWORK_CAPABILITIES_ABSENT'
        worker_runtime_integration = 'STRICT_BLENDER_BACKGROUND_WORKER_PATH_INTEGRATED_LIVE_BLENDER_VERIFICATION_PENDING'
        job_object_policy = 'KILL_ON_JOB_CLOSE_AND_ACTIVE_PROCESS_LIMIT_4'
        result = if ($tokenVerified -and $restrictedTokenVerified -and $allowedReadRestrictedTokenVerified -and $writeRestrictedTokenVerified -and $networkRestrictedTokenVerified -and $jobVerified -and $allowedReadJobVerified -and $writeJobVerified -and $networkJobVerified -and $allowedWorkspaceReadSucceeded -and $allowedWorkspaceWriteSucceeded -and $readDenied -and $networkLoopbackDenied -and $privateNetworkDenied -and $privateNetworkRestrictedTokenVerified -and $privateNetworkJobVerified) { 'APP_CONTAINER_FILESYSTEM_LOOPBACK_AND_PRIVATE_INTERFACE_NETWORK_PROBE_PASS' } else { 'FAIL' }
    }

    $json = $report | ConvertTo-Json -Depth 5
    if ($OutputPath) {
        $parent = Split-Path -Parent ([IO.Path]::GetFullPath($OutputPath))
        if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
        Set-Content -LiteralPath $OutputPath -Value $json -Encoding UTF8
    }
    Write-Output $json

    if ($report.result -ne 'APP_CONTAINER_FILESYSTEM_LOOPBACK_AND_PRIVATE_INTERFACE_NETWORK_PROBE_PASS') {
        throw 'AppContainer token, filesystem-denial, loopback, or non-loopback private-interface isolation probe failed. Do not enable strict worker mode.'
    }
}
finally {
    Remove-Item -LiteralPath $probeRoot -Recurse -Force -ErrorAction SilentlyContinue
    if ($allowedRoot) { Remove-Item -LiteralPath $allowedRoot -Recurse -Force -ErrorAction SilentlyContinue }
    if ($probeTypeLoaded -and $profileCreated) {
        [CraiAppContainerProbe]::DeleteProfile($profileName)
    }
}
