// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words IDCANCEL INSTALLLEVEL INSTALLLOGMODE INSTALLSTATE INSTALLUILEVEL

// The parts of windows_msi_update_e2e (run.ps1) that PowerShell cannot do
// well on its own, loaded with Add-Type:
//   - LineProcess: a child process whose stdout and stderr lines are
//     collected on background threads, so the test can wait for one line
//     (the helper's "verified" event, a JSON-RPC reply) while the process
//     keeps running;
//   - Msi: Windows Installer queries, and an uninstall driven through an
//     external user interface handler that answers the package guard's
//     warning with Cancel, as a user clicking Cancel would.

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace M2uE2e
{
    /// <summary>A child process with its output lines collected as they come.</summary>
    public sealed class LineProcess : IDisposable
    {
        private readonly object _lock = new object();
        private readonly List<string> _out = new List<string>();
        private readonly List<string> _err = new List<string>();

        public Process Process { get; private set; }

        /// <param name="environment">Variables to set (a null value removes one) on top of the inherited environment.</param>
        public LineProcess(string fileName, string arguments, string workingDirectory, IDictionary<string, string> environment, bool redirectInput)
        {
            var psi = new ProcessStartInfo(fileName, arguments)
            {
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                RedirectStandardInput = redirectInput,
                StandardOutputEncoding = Encoding.UTF8,
                StandardErrorEncoding = Encoding.UTF8,
            };
            if (!string.IsNullOrEmpty(workingDirectory)) psi.WorkingDirectory = workingDirectory;
            if (environment != null)
            {
                foreach (var kv in environment)
                {
                    if (kv.Value == null) psi.Environment.Remove(kv.Key);
                    else psi.Environment[kv.Key] = kv.Value;
                }
            }
            Process = new Process { StartInfo = psi };
            Process.OutputDataReceived += (s, e) => Add(_out, e.Data);
            Process.ErrorDataReceived += (s, e) => Add(_err, e.Data);
            Process.Start();
            Process.BeginOutputReadLine();
            Process.BeginErrorReadLine();
        }

        private void Add(List<string> list, string line)
        {
            if (line == null) return;
            lock (_lock)
            {
                list.Add(line);
                Monitor.PulseAll(_lock);
            }
        }

        public string[] Output { get { lock (_lock) return _out.ToArray(); } }
        public string[] Errors { get { lock (_lock) return _err.ToArray(); } }

        /// <summary>The first stdout line at or after <paramref name="from"/> that contains <paramref name="text"/>, or null on timeout.</summary>
        public string WaitForLine(string text, int timeoutMs, int from)
        {
            var deadline = DateTime.UtcNow.AddMilliseconds(timeoutMs);
            lock (_lock)
            {
                while (true)
                {
                    for (int i = Math.Max(0, from); i < _out.Count; i++)
                    {
                        if (_out[i].Contains(text)) return _out[i];
                    }
                    var left = deadline - DateTime.UtcNow;
                    if (left <= TimeSpan.Zero) return null;
                    Monitor.Wait(_lock, left < TimeSpan.FromMilliseconds(500) ? left : TimeSpan.FromMilliseconds(500));
                }
            }
        }

        public int LineCount { get { lock (_lock) return _out.Count; } }

        public void WriteLine(string line)
        {
            Process.StandardInput.WriteLine(line);
            Process.StandardInput.Flush();
        }

        /// <summary>Waits for the exit and for the output to be drained.</summary>
        public bool WaitExit(int timeoutMs)
        {
            if (!Process.WaitForExit(timeoutMs)) return false;
            Process.WaitForExit();
            return true;
        }

        public void Dispose()
        {
            try { if (!Process.HasExited) Process.Kill(); } catch (InvalidOperationException) { }
            Process.Dispose();
        }
    }

    /// <summary>Windows Installer calls.</summary>
    public static class Msi
    {
        // https://learn.microsoft.com/windows/win32/api/msi/
        [DllImport("msi.dll", CharSet = CharSet.Unicode)]
        private static extern uint MsiEnumRelatedProductsW(string upgradeCode, uint reserved, uint index, StringBuilder productCode);

        [DllImport("msi.dll", CharSet = CharSet.Unicode)]
        private static extern uint MsiGetProductInfoW(string product, string property, StringBuilder value, ref uint size);

        [DllImport("msi.dll")]
        private static extern int MsiSetInternalUI(int uiLevel, IntPtr window);

        private delegate int InstallUiHandler(IntPtr context, uint messageType, [MarshalAs(UnmanagedType.LPWStr)] string message);

        [DllImport("msi.dll", CharSet = CharSet.Unicode)]
        private static extern InstallUiHandler MsiSetExternalUIW(InstallUiHandler handler, uint messageFilter, IntPtr context);

        [DllImport("msi.dll", CharSet = CharSet.Unicode)]
        private static extern uint MsiEnableLogW(uint logMode, string logFile, uint logAttributes);

        [DllImport("msi.dll", CharSet = CharSet.Unicode)]
        private static extern uint MsiConfigureProductExW(string product, int installLevel, int installState, string commandLine);

        private const uint ERROR_SUCCESS = 0;
        private const uint ERROR_MORE_DATA = 234;

        /// <summary>The product codes of the installed products with this UpgradeCode.</summary>
        public static string[] RelatedProducts(string upgradeCode)
        {
            var found = new List<string>();
            for (uint i = 0; ; i++)
            {
                var sb = new StringBuilder(39);
                if (MsiEnumRelatedProductsW(upgradeCode, 0, i, sb) != ERROR_SUCCESS) break;
                found.Add(sb.ToString());
            }
            return found.ToArray();
        }

        /// <summary>A product property (VersionString, InstallLocation, AssignmentType, ...), or null.</summary>
        public static string ProductInfo(string product, string property)
        {
            uint size = 512;
            var sb = new StringBuilder((int)size);
            uint rc = MsiGetProductInfoW(product, property, sb, ref size);
            if (rc == ERROR_MORE_DATA)
            {
                size++;
                sb = new StringBuilder((int)size);
                rc = MsiGetProductInfoW(product, property, sb, ref size);
            }
            return rc == ERROR_SUCCESS ? sb.ToString() : null;
        }

        // INSTALLMESSAGE_USER, and the INSTALLLOGMODE bit that selects it.
        private const uint INSTALLMESSAGE_USER = 0x03000000;
        private const uint INSTALLLOGMODE_USER = 1u << 3;
        private const int IDCANCEL = 2;
        private const int INSTALLUILEVEL_NONE = 2;
        private const int INSTALLLEVEL_DEFAULT = 0;
        private const int INSTALLSTATE_ABSENT = 2;
        // Every INSTALLLOGMODE but progress, the same as `/l*v`.
        private const uint LOG_MODE_VERBOSE = 0x1FDF;

        private static readonly List<string> UserMessages = new List<string>();
        // Kept in a static field so the delegate outlives the native call.
        private static InstallUiHandler _cancelUser;

        private static int CancelUser(IntPtr context, uint messageType, string message)
        {
            if ((messageType & 0xFF000000) == INSTALLMESSAGE_USER)
            {
                lock (UserMessages) UserMessages.Add(message ?? "");
                return IDCANCEL;
            }
            return 0;
        }

        /// <summary>
        /// Uninstalls <paramref name="product"/> (REMOVE=ALL) with a user interface whose answer to
        /// every user message box is Cancel; returns the result and the texts it was shown.
        /// </summary>
        public static Tuple<uint, string[]> UninstallAnsweringCancel(string product, string logFile)
        {
            lock (UserMessages) UserMessages.Clear();
            _cancelUser = CancelUser;
            int previousLevel = MsiSetInternalUI(INSTALLUILEVEL_NONE, IntPtr.Zero);
            InstallUiHandler previous = MsiSetExternalUIW(_cancelUser, INSTALLLOGMODE_USER, IntPtr.Zero);
            try
            {
                MsiEnableLogW(LOG_MODE_VERBOSE, logFile, 0);
                uint rc = MsiConfigureProductExW(product, INSTALLLEVEL_DEFAULT, INSTALLSTATE_ABSENT, "REMOVE=ALL");
                string[] shown;
                lock (UserMessages) shown = UserMessages.ToArray();
                return Tuple.Create(rc, shown);
            }
            finally
            {
                MsiEnableLogW(0, null, 0);
                MsiSetExternalUIW(previous, 0, IntPtr.Zero);
                MsiSetInternalUI(previousLevel, IntPtr.Zero);
            }
        }
    }
}
