// Offline request echo. Never opens a real connection, executes a tool or loads RD.
using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;

class Fixture
{
    static int Main(string[] argv)
    {
        Console.InputEncoding = Console.OutputEncoding = new UTF8Encoding(false);
        if (argv[0] != "cli" || argv[1] != "connected" ||
            argv[Array.IndexOf(argv, "--connection") + 1] != Environment.GetEnvironmentVariable("REMOTE_DEBUGGER_CONNECTION") ||
            argv[Array.IndexOf(argv, "--request") + 1] != "-" || Array.IndexOf(argv, "--cancel-on-stdin-close") < 0) return 2;
        var json = new JavaScriptSerializer();
        string line = Console.ReadLine(), log = Environment.GetEnvironmentVariable("MCP_TEST_LOG");
        var request = json.Deserialize<Dictionary<string, object>>(line);
        string op = (string)request["operation"];
        File.AppendAllText(log, op + "\n");
        string target = op.StartsWith("local.") ? "local-" + new string('a', 32) :
            op == "reports" ? "local-reports" : new string('A', 64) + "." + new string('B', 64);
        var args = (Dictionary<string, object>)request["args"];
        if (op == "command" && (string)args["file"] == "wait-until-cancelled")
        {
            File.WriteAllText(log + ".ready", "");
            if (Console.ReadLine() == null) File.AppendAllText(log, "eof\n");
            return 1;
        }
        bool missing = op == "process.info" && (int)args["pid"] == 99999;
        var data = new { request, data = "/9j/2Q==", sessionId = new string('C', 64),
            frameId = new string('d', 32), applied = !line.Contains("unconfirmed") };
        Console.WriteLine(json.Serialize(new { id = request["id"], targetId = target, machine = "FIXTURE",
            ok = !missing, rpcOk = !missing, error = missing ? "not_connected" : null,
            exitCode = line.Contains("nonzero") ? 7 : 0, data }));
        return missing ? 1 : 0;
    }
}
