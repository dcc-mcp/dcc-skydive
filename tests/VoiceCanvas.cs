// A disposable native accessibility target. No input automation or file I/O.
using System;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;

internal static class VoiceCanvas {
    [STAThread]
    static void Main(string[] args) {
        var zh = args.Length == 1 && args[0] == "--zh";
        var box = new StackPanel { Margin = new Thickness(24) };
        var window = new Window { Title = "DCC SkyDive | Voice Canvas", Left = 40, Top = 150, Width = 530, Height = 310,
            Background = new SolidColorBrush(Color.FromRgb(20,35,56)), Foreground = Brushes.White, FontSize = 20,
            Content = box };
        var title = new TextBox { Height = 42, Padding = new Thickness(8,4,8,4), Margin = new Thickness(0,18,0,14) };
        if (zh) window.Title = "DCC SkyDive | 语音测试画布";
        AutomationProperties.SetName(title, zh ? "标题" : "Title");
        var grid = new CheckBox { Content = zh ? "网格" : "Grid", Foreground = Brushes.White, VerticalAlignment = VerticalAlignment.Center };
        var apply = new Button { Content = zh ? "应用" : "Apply", Width = 140, Height = 42 };
        var status = new TextBlock { Text = zh ? "待输入" : "Ready", Margin = new Thickness(0,20,0,0), Foreground = Brushes.Aquamarine };
        if (zh) {
            int edits=0, changes=0;
            Action update=delegate { status.Text = "标题编辑 " + edits + " 次  ·  网格切换 " + changes + " 次"; };
            title.TextChanged += delegate { edits++; update(); };
            grid.Checked += delegate { changes++; update(); };
            grid.Unchecked += delegate { changes++; update(); };
        }
        apply.Click += delegate { status.Text = "Applied   /   " + title.Text + "   /   Grid = " + grid.IsChecked; };
        box.Children.Add(new TextBlock {Text = zh ? "语音测试画布    /    标题" : "DCC SkyDive    /    Voice Canvas"});
        box.Children.Add(title);
        var row = new DockPanel();
        DockPanel.SetDock(apply, Dock.Right);
        row.Children.Add(apply);
        row.Children.Add(grid);
        box.Children.Add(row);
        box.Children.Add(status);
        new Application().Run(window);
    }
}
