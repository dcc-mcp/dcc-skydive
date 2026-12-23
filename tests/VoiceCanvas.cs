// A disposable native accessibility target. No input automation or file I/O.
using System;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;

internal static class VoiceCanvas {
    [STAThread]
    static void Main() {
        var box = new StackPanel { Margin = new Thickness(24) };
        var window = new Window { Title = "DCC Buddy | Voice Canvas", Left = 40, Top = 150, Width = 530, Height = 310,
            Background = new SolidColorBrush(Color.FromRgb(20,35,56)), Foreground = Brushes.White, FontSize = 20,
            Content = box };
        var title = new TextBox { Height = 42, Padding = new Thickness(8,4,8,4), Margin = new Thickness(0,18,0,14) };
        AutomationProperties.SetName(title, "Title");
        var grid = new CheckBox { Content = "Grid", Foreground = Brushes.White, VerticalAlignment = VerticalAlignment.Center };
        var apply = new Button { Content = "Apply", Width = 140, Height = 42 };
        var status = new TextBlock { Text = "Ready", Margin = new Thickness(0,20,0,0), Foreground = Brushes.Aquamarine };
        apply.Click += delegate { status.Text = "Applied   /   " + title.Text + "   /   Grid = " + grid.IsChecked; };
        box.Children.Add(new TextBlock {Text = "DCC Buddy    /    Voice Canvas"});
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
