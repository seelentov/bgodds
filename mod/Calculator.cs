using System;
using System.Collections;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Threading;

namespace BgOdds
{
    // Talks to the bgodds program: one JSON line out, one JSON line back, on a background thread.
    // The program exits by itself when its stdin closes, so it never outlives the game.
    class Calculator
    {
        readonly string path;
        readonly object gate = new object();
        readonly AutoResetEvent wake = new AutoResetEvent(false);
        Job next, done;
        Process process;

        public class Job
        {
            public string Request, Answer;
            public object Tag;
        }

        public Calculator(string path)
        {
            this.path = path;
            new Thread(Work) { IsBackground = true, Name = "BgOdds" }.Start();
        }

        // Only the newest request matters: one that has not started yet is replaced.
        public void Ask(string request, object tag)
        {
            lock (gate) next = new Job { Request = request, Tag = tag };
            wake.Set();
        }

        public bool TryGet(out Job job)
        {
            lock (gate) { job = done; done = null; }
            return job != null;
        }

        void Work()
        {
            while (true)
            {
                wake.WaitOne();
                Job job;
                lock (gate) { job = next; next = null; }
                if (job == null) continue;
                try
                {
                    if (process == null || process.HasExited) process = Start();
                    process.StandardInput.WriteLine(job.Request);
                    process.StandardInput.Flush();
                    job.Answer = process.StandardOutput.ReadLine() ?? "{\"error\":\"bgodds stopped\"}";
                }
                catch (Exception e)
                {
                    Plugin.Log.LogError(e);
                    process = null;
                    job.Answer = "{\"error\":\"cannot run bgodds, see LogOutput.log\"}";
                }
                lock (gate) done = job;
            }
        }

        Process Start()
        {
            var info = new ProcessStartInfo(path) { UseShellExecute = false, RedirectStandardInput = true, RedirectStandardOutput = true };
            // BepInEx's loader must not be injected into the calculator.
            foreach (var key in info.EnvironmentVariables.Keys.Cast<string>().ToList())
                if (key.StartsWith("DYLD_", StringComparison.OrdinalIgnoreCase) || key.StartsWith("DOORSTOP_", StringComparison.OrdinalIgnoreCase))
                    info.EnvironmentVariables.Remove(key);
            return Process.Start(info);
        }
    }
}
