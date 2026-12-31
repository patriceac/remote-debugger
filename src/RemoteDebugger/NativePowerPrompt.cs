#if RD_NATIVE_DESKTOP
using System.Globalization;
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

// The same masked control remains on the controller's UI thread. The dialog
// borrows the containing panel and receives only empty/nonempty notifications.
internal sealed class NativePowerPrompt : IDisposable
{
    private enum Choice { Cancel, Confirm, Password, Pin, Once }
    [Flags] private enum Action { Clear = 1, Focus = 2 }
    private delegate int Editor(nint dialog, Action action, nint label);
    private delegate int Prompt(nint owner, nint panel, byte[] metadata, nuint length, Editor editor);
    private static readonly Prompt Show = NativeFrames.Export<Prompt>("rd_power_prompt");
    [DllImport("user32.dll", EntryPoint = "PostMessageW")]
    private static extern bool PostMessage(nint hwnd, uint message, nuint filled, nint reserved);

    private readonly Forms.TextBox secret = new() { UseSystemPasswordChar = true, MaxLength = 512, BorderStyle = Forms.BorderStyle.None };
    private readonly Forms.Panel field;
    private readonly Font font;
    private readonly byte[] metadata;
    private Choice choice;
    private nint dialog;
    private readonly bool attended, available;

    internal NativePowerPrompt(string machine, bool? savedPin)
        : this("attended", machine, savedPin, "", false, false) { }

    internal NativePowerPrompt(PowerPreflight before, bool restart)
        : this(restart ? "restart" : "shutdown", before.Machine, null, before.Account,
            restart && before.OneTimeLoginAvailable, before.ExpectedReturn == "existing_automatic_desktop") { }

    private NativePowerPrompt(string kind, string machine, bool? savedPin, string account, bool available, bool automatic)
    {
        attended = kind == "attended";
        this.available = available;
        metadata = JsonSerializer.SerializeToUtf8Bytes(new
        {
            kind, machine, local = Environment.MachineName, savedPin, account, available, automatic,
            language = UiCulture.Resolve(UiCulture.ApplicationLanguage ?? CultureInfo.CurrentUICulture).TwoLetterISOLanguageName,
            dark = AppTheme.Dark
        }, Json.Options);
        secret.Name = attended ? "windowsSecret" : "oneTimePassword";
        font = new Font("Segoe UI", attended ? 11 : 12.5f);
        secret.Font = font;
        field = ConnectionField.Wrap(secret, attended ? 34 : 42,
            attended && AppTheme.Dark ? Color.FromArgb(25, 25, 25) : null,
            attended && AppTheme.Dark ? Color.FromArgb(0, 224, 233) : null);
        field.Dock = Forms.DockStyle.None;
        if (attended) field.SizeChanged += (_, _) =>
        {
            int inset = (int)Math.Round(10.0 * field.DeviceDpi / 96);
            secret.SetBounds(inset, (field.Height - secret.PreferredHeight) / 2,
                Math.Max(0, field.Width - 2 * inset), secret.PreferredHeight);
        };
        AppTheme.Apply(field);
        // Only the unsaved case changes its outcome text while typing.
        bool filled = false;
        if (attended && !savedPin.HasValue) secret.TextChanged += (_, _) =>
        {
            if (dialog == 0 || filled == (secret.TextLength != 0)) return;
            filled = secret.TextLength != 0;
            PostMessage(dialog, 0x8000 + 0x215, filled ? 1u : 0u, 0);
        };
    }

    private int UpdateField(nint hwnd, Action action, nint label)
    {
        try
        {
            dialog = hwnd;
            if (label != 0) secret.AccessibleName = Marshal.PtrToStringUni(label);
            if (action.HasFlag(Action.Clear)) secret.Clear();
            if (action.HasFlag(Action.Focus)) secret.Focus();
            return 1;
        }
        catch (Exception) { return 0; } // Never unwind through the native message loop.
    }

    internal Forms.DialogResult ShowDialog(Forms.IWin32Window owner)
    {
        try
        {
            field.CreateControl();
            choice = (Choice)Show(owner.Handle, field.Handle, metadata, (nuint)metadata.Length, UpdateField);
            return choice switch
            {
                Choice.Cancel => Forms.DialogResult.Cancel,
                Choice.Confirm => Forms.DialogResult.OK,
                Choice.Password or Choice.Pin when attended => Forms.DialogResult.OK,
                Choice.Once when available => Forms.DialogResult.OK,
                _ => throw new InvalidOperationException("The Windows restart dialog could not be displayed.")
            };
        }
        finally { dialog = 0; }
    }

    internal (string Value, bool IsPin)? Replacement =>
        choice is Choice.Password or Choice.Pin && secret.TextLength != 0 ? (secret.Text, choice == Choice.Pin) : null;
    internal bool OneTimeLogin => choice == Choice.Once && available;
    internal string Password => OneTimeLogin ? secret.Text : "";
    public void Dispose()
    {
        secret.Clear();
        field.Dispose();
        font.Dispose();
    }
}
#endif
