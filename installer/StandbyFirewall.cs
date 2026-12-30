using System;

#if FIREWALL_HELPER
using System.IO;
using System.Security.Cryptography;
[assembly: System.Reflection.AssemblyFileVersion("0.12.7.0")]
[assembly: System.Reflection.AssemblyTitle("Remote Debugger LAN repair")]
#endif

internal static class StandbyFirewall
{
    public static int MigrationPort(int protocol)
    {
        return protocol == 6 ? 45832 : protocol == 17 ? 45833 : 0;
    }

    // Only Windows' existing unrestricted app grants qualify. Leave custom
    // address, port, interface and user restrictions alone.
    public static bool IsSource(dynamic rule, string application, int protocol)
    {
        return MigrationPort(protocol) != 0 && rule.Protocol == protocol &&
            rule.Enabled && rule.Direction == 1 && rule.Action == 1 && (rule.Profiles & 4) != 0 &&
            string.Equals(rule.ApplicationName, application, StringComparison.OrdinalIgnoreCase) &&
            rule.LocalPorts == "*" && rule.RemotePorts == "*" &&
            rule.LocalAddresses == "*" && rule.RemoteAddresses == "*" &&
            rule.InterfaceTypes == "All" && rule.Interfaces == null && string.IsNullOrEmpty(rule.ServiceName) &&
            rule.SecureFlags == 0 && string.IsNullOrEmpty(rule.LocalUserAuthorizedList) &&
            string.IsNullOrEmpty(rule.RemoteUserAuthorizedList) && string.IsNullOrEmpty(rule.RemoteMachineAuthorizedList);
    }

#if FIREWALL_HELPER
    private static int Main()
    {
        try
        {
            string root = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "RemoteDebugger");
            string previous = Path.Combine(root, "RemoteDebugger.exe");
            string receiver = Path.Combine(root, @"Support\RemoteDebugger.Standby.exe");
            using (var stream = File.OpenRead(receiver))
            using (var sha = SHA256.Create())
                if (BitConverter.ToString(sha.ComputeHash(stream)).Replace("-", "") != TrialImage.Sha256) return 2;

            dynamic policy = Activator.CreateInstance(Type.GetTypeFromProgID("HNetCfg.FwPolicy2", true));
            dynamic rules = policy.Rules;
            foreach (int protocol in new[] { 6, 17 })
            {
                string name = "Remote Debugger - Migrated LAN " + (protocol == 6 ? "TCP" : "UDP");
                bool allowed = false, exists = false;
                foreach (dynamic rule in rules)
                {
                    if (rule.Name == name) exists = true;
                    if (IsSource(rule, previous, protocol)) allowed = true;
                }
                if (!allowed || exists) continue;
                dynamic grant = Activator.CreateInstance(Type.GetTypeFromProgID("HNetCfg.FWRule", true));
                grant.Name = name;
                grant.ApplicationName = receiver;
                grant.Direction = 1;
                grant.Profiles = 4;
                grant.Protocol = protocol;
                grant.LocalPorts = MigrationPort(protocol).ToString();
                grant.RemoteAddresses = "LocalSubnet";
                grant.Action = 1;
                grant.Enabled = true;
                rules.Add(grant);
            }
            return 0;
        }
        catch (Exception error) { Console.Error.WriteLine(error.Message); return 1; }
    }
#endif
}
