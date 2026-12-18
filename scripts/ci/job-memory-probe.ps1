# Starts a program suspended inside a Job Object with an optional per-process memory
# limit, the same limit the Windows Driver Host sandbox applies, and reports its exit code.
param(
    [Parameter(Mandatory)] [string] $Program,
    [Parameter(Mandatory)] [string] $Arguments,
    [UInt64] $ProcessMemoryLimit = 0
)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class JobProbe {
    [StructLayout(LayoutKind.Sequential)] struct BASIC { public long a; public long b; public uint LimitFlags; public UIntPtr c; public UIntPtr d; public uint e; public UIntPtr f; public uint g; public uint h; }
    [StructLayout(LayoutKind.Sequential)] struct IO { public ulong a, b, c, d, e, f; }
    [StructLayout(LayoutKind.Sequential)] struct EXT { public BASIC Basic; public IO Io; public UIntPtr ProcessMemoryLimit; public UIntPtr j; public UIntPtr k; public UIntPtr l; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct SI { public int cb; public string r, d, t; public int x, y, w, h, cx, cy, fa, fl; public short sw, cr; public IntPtr r2, i, o, e; }
    [StructLayout(LayoutKind.Sequential)] struct PI { public IntPtr hProcess, hThread; public int pid, tid; }
    [DllImport("kernel32", SetLastError = true)] static extern IntPtr CreateJobObjectW(IntPtr a, IntPtr n);
    [DllImport("kernel32", SetLastError = true)] static extern bool SetInformationJobObject(IntPtr j, int c, ref EXT i, int l);
    [DllImport("kernel32", SetLastError = true)] static extern bool AssignProcessToJobObject(IntPtr j, IntPtr p);
    [DllImport("kernel32", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool CreateProcessW(string app, System.Text.StringBuilder cmd, IntPtr pa, IntPtr ta, bool inh, uint flags, IntPtr env, string cwd, ref SI si, out PI pi);
    [DllImport("kernel32")] static extern uint ResumeThread(IntPtr t);
    [DllImport("kernel32")] static extern uint WaitForSingleObject(IntPtr h, uint ms);
    [DllImport("kernel32")] static extern bool GetExitCodeProcess(IntPtr h, out uint c);
    [DllImport("kernel32")] static extern bool TerminateJobObject(IntPtr j, uint c);
    public static string Run(string program, string args, ulong limit) {
        IntPtr job = CreateJobObjectW(IntPtr.Zero, IntPtr.Zero);
        var ext = new EXT();
        ext.Basic.LimitFlags = 0x2000; // KILL_ON_JOB_CLOSE
        if (limit > 0) { ext.Basic.LimitFlags |= 0x100; ext.ProcessMemoryLimit = new UIntPtr(limit); }
        if (!SetInformationJobObject(job, 9, ref ext, Marshal.SizeOf(typeof(EXT)))) return "set_info_error:" + Marshal.GetLastWin32Error();
        var si = new SI(); si.cb = Marshal.SizeOf(typeof(SI)); PI pi;
        var cmd = new System.Text.StringBuilder("\"" + program + "\" " + args);
        if (!CreateProcessW(program, cmd, IntPtr.Zero, IntPtr.Zero, false, 0x4 | 0x08000000, IntPtr.Zero, null, ref si, out pi)) return "create_error:" + Marshal.GetLastWin32Error();
        if (!AssignProcessToJobObject(job, pi.hProcess)) return "assign_error:" + Marshal.GetLastWin32Error();
        ResumeThread(pi.hThread);
        if (WaitForSingleObject(pi.hProcess, 30000) != 0) { TerminateJobObject(job, 1); return "timeout"; }
        uint code; GetExitCodeProcess(pi.hProcess, out code);
        return "exit=0x" + code.ToString("x8");
    }
}
'@
"limit=$ProcessMemoryLimit $([JobProbe]::Run($Program, $Arguments, $ProcessMemoryLimit))"
