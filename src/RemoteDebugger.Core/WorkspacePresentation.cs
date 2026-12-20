using System.Text.Json;
using System.Text.Json.Nodes;

namespace RemoteDebugger.Core;

public sealed record WorkspaceAvailability(bool CanPair, bool CanOperate, bool CanCancel, bool CanDownload)
{
    public static WorkspaceAvailability For(bool session, bool healthy, bool pairing, bool terminating, bool action, bool selectedFile)
    {
        bool operate = session && healthy && !pairing && !terminating;
        return new(!session && !pairing && !terminating, operate, session && action && !terminating, operate && selectedFile);
    }
}

public static class WorkspacePresentation
{
    public static (string Status, string Detail) Footer(int page, string connection, string screen, string resources,
        string files, string diagnostics, string host, string measurements, string directory, string operation) => page switch
    {
        1 => (UiText.RemoteScreen, screen),
        2 => (resources, measurements),
        3 => (files, string.IsNullOrWhiteSpace(directory) ? UiText.Workspace : directory),
        4 => (diagnostics, UiText.ActionPrefix + operation),
        _ => (connection, string.IsNullOrWhiteSpace(host) ? UiText.EnterRemoteAddress : UiText.PcPrefix + host)
    };

    public static string Identity(bool session, bool healthy, string host, string fingerprint) => !session
        ? UiText.NoAuthenticatedConnection
        : $"{(healthy ? UiText.VerifiedIdentity : UiText.LastVerifiedIdentity)} · {host} · {fingerprint[..Math.Min(16, fingerprint.Length)]}…";

    public static string EditableArguments(string template)
    {
        var value = JsonNode.Parse(template) as JsonObject ?? throw new JsonException(UiText.ArgumentsMustBeObject);
        value.Remove("pid");
        return value.ToJsonString(new JsonSerializerOptions { WriteIndented = true });
    }

    public static JsonElement DiagnosticArguments(string text, int? pid)
    {
        var value = JsonSerializer.Deserialize<JsonElement>(text);
        if (value.ValueKind != JsonValueKind.Object) throw new JsonException(UiText.ArgumentsMustBeObject);
        var args = new Dictionary<string, JsonElement>(StringComparer.OrdinalIgnoreCase);
        foreach (var field in value.EnumerateObject())
        {
            if (field.Name.Equals("pid", StringComparison.OrdinalIgnoreCase)) throw new JsonException(UiText.Get("DiagnosticPidReserved"));
            if (!args.TryAdd(field.Name, field.Value)) throw new JsonException($"{UiText.InvalidJsonArguments} ({field.Name})");
        }
        if (pid.HasValue) args.Add("pid", JsonSerializer.SerializeToElement(pid.Value));
        return JsonSerializer.SerializeToElement(args);
    }

    public static bool UsesPid(string template) => JsonNode.Parse(template) is JsonObject value && value.ContainsKey("pid");
}
