using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed class PagePanel : Forms.Panel
{
    public PagePanel(string title) { Text = title; BackColor = Color.Transparent; }
    public PagePanel(Func<string> title) : this(title()) => this.SetText(title);
}

public sealed class PageSwitcher : Forms.UserControl
{
    private readonly Forms.Panel body = new() { Dock = Forms.DockStyle.Fill, BackColor = Color.Transparent };
    private readonly List<PagePanel> pages = [];
    private int selected = -1;

    public PageSwitcher() => Controls.Add(body);

    public void AddPage(PagePanel page)
    {
        ArgumentNullException.ThrowIfNull(page);
        page.Dock = Forms.DockStyle.Fill;
        page.Visible = false;
        pages.Add(page);
        body.Controls.Add(page);
        if (selected < 0) SelectedIndex = 0;
    }

    public int SelectedIndex
    {
        get => selected;
        set
        {
            if (value < 0 || value >= pages.Count) throw new ArgumentOutOfRangeException(nameof(value));
            selected = value;
            for (int i = 0; i < pages.Count; i++)
                pages[i].Visible = i == value;
            pages[value].BringToFront();
            SelectedIndexChanged?.Invoke(this, EventArgs.Empty);
        }
    }

    public event EventHandler? SelectedIndexChanged;
}
