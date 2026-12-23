namespace RemoteDebugger;

internal enum ChatGptError { SignIn, Restricted, Limit, Unsupported, InvalidReply, Unavailable, NoScreen, Unconfirmed }

internal sealed class ChatGptException(ChatGptError reason) : Exception(reason.ToString())
{
    internal ChatGptError Reason { get; } = reason;
}

internal enum ChatGptMode { Ask, Auto, View }

internal static class ChatGptSettings
{
    internal static ChatGptMode Load(string root)
    {
        try
        {
            return File.ReadAllText(Path.Combine(root, "ChatGPT", "mode.txt")) switch
            {
                "Auto" => ChatGptMode.Auto,
                "View" => ChatGptMode.View,
                _ => ChatGptMode.Ask
            };
        }
        catch (Exception ex) when (ex is FileNotFoundException or DirectoryNotFoundException) { return ChatGptMode.Auto; }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return ChatGptMode.Ask; }
    }

    internal static void Save(string root, ChatGptMode mode)
    {
        string directory = Directory.CreateDirectory(Path.Combine(root, "ChatGPT")).FullName;
        string path = Path.Combine(directory, "mode.txt");
        File.WriteAllText(path, mode.ToString());
    }
}
