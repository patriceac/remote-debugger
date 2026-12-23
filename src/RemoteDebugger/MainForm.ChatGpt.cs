using System.Diagnostics;
using System.Drawing.Drawing2D;
using System.Text.Json;
using System.Text.Json.Nodes;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private readonly Forms.Button chatToggle = Button(() => "ChatGPT", "chatGpt", 96);
    private readonly Forms.Button fullScreenChat = Button(() => "ChatGPT", "fullScreenChatGpt", 96);
    private readonly ChatGptPanel chatPanel = new();
    private readonly JsonArray chatHistory = [];
    private ChatGptAuth? chatAuth;
    private ChatGptAuth ChatAuth => chatAuth ??= new ChatGptAuth(root);
    private ChatGptMode chatMode;
    private CancellationTokenSource? chatRun, chatLogin;
    private bool chatOpen, chatSignedOutFrame, controlling;
    private long chatFrameNumber;
    private ChatGptAction? chatMarker;
    private Size chatImageSize;

    private bool ChatHasScreen => isUpdateAdmin && rolePages.SelectedIndex == 1 && controllerPages.SelectedIndex == 1 &&
        supportSession && heartbeatHealthy && liveFrameFresh && !trayVisible && !terminating && !quitting &&
        !powerBusy && !selectingSignInField && !clientUpdateBusy && !chatSignedOutFrame &&
        WindowState != Forms.FormWindowState.Minimized && liveStream is { IsCancellationRequested: false } &&
        client is { ScreenSwitchingDesktop: false, SignInDesktopInput: false } && geometry != null && screen.Image != null;

    private bool ChatCanControl => ChatHasScreen && CanSendFocusedInput() && inputState.Enabled && !inputState.Suspended;

    private void InitializeChat()
    {
        chatMode = ChatGptSettings.Load(root);
        chatToggle.Click += (_, _) => ToggleChat();
        fullScreenChat.Click += (_, _) => ToggleChat();
        chatPanel.Settings += ChatSettings;
        chatPanel.Stopped += StopChatTask;
        chatPanel.Submitted += async question => await SubmitChatAsync(question);
        chatPanel.Connect += async () =>
        {
            if (chatLogin != null) chatLogin.Cancel();
            else await SignInChatAsync(ChatAuth.Selected);
        };
        screenSurface.Resize += (_, _) => SizeChat();
        screen.Paint += DrawChatMarker;
    }

    private void SizeChat()
    {
        if (chatOpen) chatPanel.Width = Math.Clamp(screenSurface.Width / 3, HeaderPixels(286), HeaderPixels(358));
    }

    private void RefreshChatAccess()
    {
        bool ready = ChatHasScreen;
        chatToggle.Enabled = fullScreenChat.Enabled = chatOpen || ready;
        if (!chatOpen) return;
        if (chatSignedOutFrame || !supportSession || terminating || trayVisible) CloseChat();
        else if (!ready || controlling && !ChatCanControl) StopChatTask();
    }

    private void ToggleChat()
    {
        if (DismissChat() || !ChatHasScreen) return;
        chatOpen = true;
        SizeChat();
        chatPanel.Reset(ChatAuth.SignedIn);
        chatPanel.Visible = true;
        ChatSelected(true);
        chatPanel.FocusComposer();
        RefreshInputStatus();
    }

    private void ChatSelected(bool selected)
    {
        foreach (var toggle in new[] { chatToggle, fullScreenChat })
        {
            toggle.FlatAppearance.BorderColor = selected ? Color.FromArgb(0, 204, 219) : AppTheme.Line(Divider);
            toggle.AccessibleDescription = selected ? UiText.Get("ChatCloseHint") : "ChatGPT";
            toggle.Invalidate();
        }
    }

    private bool DismissChat()
    {
        if (!chatOpen) return false;
        CloseChat();
        screen.Focus();
        return true;
    }

    protected override bool ProcessCmdKey(ref Forms.Message msg, Forms.Keys keyData)
    {
        if (keyData == Forms.Keys.Escape && DismissChat()) return true;
        return base.ProcessCmdKey(ref msg, keyData);
    }

    private void CloseChat()
    {
        if (!chatOpen) return;
        chatOpen = false;
        chatLogin?.Cancel();
        chatLogin = null;
        StopChatTask();
        chatHistory.Clear();
        chatPanel.Visible = false;
        chatPanel.Reset(true);
        ChatSelected(false);
    }

    private void StopChatTask()
    {
        if (chatRun == null) return;
        chatRun.Cancel();
        chatRun = null;
        controlling = false;
        chatMarker = null;
        screen.Invalidate();
        if (chatOpen) chatPanel.Finish(UiText.Get("ChatStopped"));
    }

    private async Task SubmitChatAsync(string question)
    {
        if (!chatOpen || chatRun != null || chatLogin != null || !ChatAuth.SignedIn) return;
        if (!ChatHasScreen || client is not { } target || liveStream is not { } stream)
        {
            chatPanel.Reply(UiText.Get("ChatNoScreen"));
            return;
        }
        var mode = ChatCanControl ? chatMode : ChatGptMode.View;
        var generation = sessionGeneration;
        using var run = CancellationTokenSource.CreateLinkedTokenSource(stream.Token);
        chatRun = run;
        controlling = mode != ChatGptMode.View;
        chatPanel.ShowQuestion(question);
        long afterInput = 0;

        void CheckSession()
        {
            run.Token.ThrowIfCancellationRequested();
            if (!chatOpen || !ReferenceEquals(chatRun, run) || !ReferenceEquals(client, target) ||
                generation != sessionGeneration || !ReferenceEquals(liveStream, stream) ||
                !ChatHasScreen || mode != ChatGptMode.View && !ChatCanControl) throw new ChatGptException(ChatGptError.NoScreen);
        }

        ChatGptFrame Capture()
        {
            CheckSession();
            // The streaming decoder owns the displayed bitmap. Copy on the UI thread before any await.
            var source = screen.Image!;
            double scale = Math.Min(1, 1600d / Math.Max(source.Width, source.Height));
            chatImageSize = new Size(Math.Max(1, (int)Math.Round(source.Width * scale)), Math.Max(1, (int)Math.Round(source.Height * scale)));
            return new(new Bitmap(source, chatImageSize), geometry!);
        }

        async Task<bool> Send(ChatGptAction action, CancellationToken token)
        {
            CheckSession();
            if (!controlling || action.Input == null) return false;
            var reply = RemoteClient.Require(await target.SendInputAsync(action.Input, token, fromSignInDesktop: false));
            afterInput = chatFrameNumber;
            return reply.TryGetProperty("applied", out var applied) && applied.ValueKind == JsonValueKind.True;
        }

        async Task WaitForFrame(CancellationToken token)
        {
            await Task.Delay(250, token);
            CheckSession();
            if (chatFrameNumber > afterInput) return;
            // Idle streams suppress identical frames. Ask for a refresh instead of repeating an input.
            try { RemoteClient.Require(await target.CallAsync("screen.refresh", ct: token, seconds: 5)); }
            catch (Exception) when (!token.IsCancellationRequested) { throw new ChatGptException(ChatGptError.NoScreen); }
            for (int i = 0; i < 50 && chatFrameNumber == afterInput; ++i) await Task.Delay(100, token);
            CheckSession();
            if (chatFrameNumber == afterInput) throw new ChatGptException(ChatGptError.NoScreen);
        }

        void Display(ChatGptStep step)
        {
            CheckSession();
            chatMarker = step.Action;
            screen.Invalidate();
            chatPanel.Step(step);
        }

        try
        {
            var task = new ChatGptTask(new ChatGptResponses(ChatAuth.AccessTokenAsync), target.Connection.IsAndroid, mode,
                Capture, Send, WaitForFrame, Display);
            string answer = await task.RunAsync(question, chatHistory, run.Token);
            CheckSession();
            chatHistory.Add(new JsonObject { ["role"] = "user", ["content"] = question });
            chatHistory.Add(new JsonObject { ["role"] = "assistant", ["content"] = answer });
            while (chatHistory.Count > 6) chatHistory.RemoveAt(0);
            chatPanel.Finish(answer);
        }
        catch (Exception error)
        {
            if (chatRun != run) return;
            if (!ChatAuth.SignedIn) chatPanel.Reset(false);
            chatPanel.Finish(UiText.Get(error is ChatGptException failure ? failure.Reason switch
            {
                ChatGptError.SignIn => "ChatSignAgain", ChatGptError.Restricted => "ChatDenied",
                ChatGptError.Limit => "ChatLimit", ChatGptError.InvalidReply => "ChatInvalid",
                ChatGptError.Unsupported => "ChatUnsupported", ChatGptError.NoScreen => "ChatNoScreen",
                ChatGptError.Unconfirmed => "ChatUnconfirmed", _ => "ChatUnavailable"
            } : run.IsCancellationRequested ? "ChatStopped" : "ChatUnavailable"));
        }
        finally
        {
            if (chatRun == run)
            {
                chatRun = null;
                controlling = false;
                chatMarker = null;
                screen.Invalidate();
            }
        }
    }

    private void DrawChatMarker(object? sender, Forms.PaintEventArgs e)
    {
        if (chatMarker is not { X: >= 0 } action || geometry == null || chatImageSize.IsEmpty) return;
        PointF? PointAt(int x, int y) => RemoteScreenView.MapCursor(geometry, screen.ClientSize,
            new Point(geometry.X + (int)((long)x * geometry.Width / chatImageSize.Width),
                geometry.Y + (int)((long)y * geometry.Height / chatImageSize.Height)));
        if (PointAt(action.X, action.Y) is not { } start) return;
        var end = action.EndX >= 0 ? PointAt(action.EndX, action.EndY) : null;
        int radius = HeaderPixels(12);
        e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
        foreach (var color in new[] { Color.Black, Color.Cyan })
        {
            using var pen = new Pen(color, HeaderPixels(color == Color.Black ? 5 : 3));
            e.Graphics.DrawEllipse(pen, start.X - radius, start.Y - radius, radius * 2, radius * 2);
            if (end != null)
            {
                pen.EndCap = LineCap.ArrowAnchor;
                e.Graphics.DrawLine(pen, start, end.Value);
            }
        }
    }

    private void ChatSettings(Forms.Control anchor)
    {
        var menu = new Forms.ContextMenuStrip();
        AppTheme.ConfigureMenu(menu);
        var accounts = ChatAuth.Accounts;
        for (int i = 0; i < accounts.Count; ++i)
        {
            int index = i;
            var account = new Forms.ToolStripMenuItem(accounts[i].Replace("&", "&&")) { Checked = ChatAuth.SignedIn && i == ChatAuth.Selected };
            account.Click += async (_, _) => await SignInChatAsync(index);
            menu.Items.Add(account);
        }
        menu.Items.Add(UiText.Get(accounts.Count == 0 ? "ChatConnect" : "ChatAccountOther"), null, async (_, _) => await SignInChatAsync(-1));
        menu.Items.Add(new Forms.ToolStripSeparator());
        bool canControl = ChatCanControl;
        foreach (var mode in new[] { ChatGptMode.View, ChatGptMode.Ask, ChatGptMode.Auto })
        {
            var option = new Forms.ToolStripMenuItem(UiText.Get(mode == ChatGptMode.View ? "ViewOnly" : "Chat" + mode))
            {
                Checked = mode == (canControl ? chatMode : ChatGptMode.View),
                Enabled = canControl,
                ToolTipText = UiText.Get("Chat" + mode + "Hint")
            };
            option.Click += (_, _) =>
            {
                if (chatMode == mode) return;
                StopChatTask();
                try { ChatGptSettings.Save(root, mode); chatMode = mode; }
                catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { chatPanel.Reply(UiText.Get("ChatModeSaveFailed")); }
            };
            menu.Items.Add(option);
        }
        if (!canControl) menu.Items.Add(UiText.Get("ChatViewLocked")).Enabled = false;
        menu.Items.Add(new Forms.ToolStripSeparator());
        menu.Items.Add(UiText.Get("ChatUsage"), null, (_, _) =>
        {
            try { LaunchChatBrowser(new Uri("https://chatgpt.com/settings/usage")); }
            catch (Exception) { chatPanel.Reply(UiText.Get("ChatUnavailable")); }
        });
        if (ChatAuth.Account.Length != 0) menu.Items.Add(UiText.Get("ChatAccountSignOut"), null, async (_, _) =>
        {
            StopChatTask();
            chatHistory.Clear();
            var revoke = ChatAuth.SignOutAsync();
            chatPanel.Reset(ChatAuth.SignedIn);
            try { await revoke; }
            catch (ChatGptException)
            {
                if (chatOpen) chatPanel.Reply(UiText.Get(ChatAuth.SignedIn ? "ChatUnavailable" : "ChatAccountRevokeFailed"));
            }
        });
        menu.Closed += (_, _) => PostUi(menu.Dispose);
        menu.Show(anchor, new Point(0, 0), Forms.ToolStripDropDownDirection.AboveRight);
    }

    private static void LaunchChatBrowser(Uri uri) => Process.Start(new ProcessStartInfo(uri.AbsoluteUri) { UseShellExecute = true });

    private async Task SignInChatAsync(int index)
    {
        if (!chatOpen || chatLogin != null) return;
        StopChatTask();
        chatHistory.Clear();
        using var login = new CancellationTokenSource();
        chatLogin = login;
        chatPanel.Reset(false, pending: true);
        chatPanel.FocusComposer();
        string? status = null;
        try
        {
            await ChatAuth.SignInAsync(index, LaunchChatBrowser, UiText.Get("ChatReturn"), login.Token);
            status = UiText.Get("ChatAccountWelcome") + ".\n\n" + UiText.Get("ChatAccountPlan");
        }
        catch (OperationCanceledException) when (login.IsCancellationRequested) { }
        catch (ChatGptException ex) { status = UiText.Get(ex.Reason == ChatGptError.Restricted ? "ChatDenied" : "ChatAccountFailed"); }
        if (chatLogin != login) return;
        chatLogin = null;
        chatPanel.Reset(ChatAuth.SignedIn);
        if (status != null) chatPanel.Reply(status, transient: ChatAuth.SignedIn);
        chatPanel.FocusComposer();
    }
}
