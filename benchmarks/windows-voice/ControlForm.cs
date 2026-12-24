// Disposable WPF target. It has no automation, IPC, input or file access.
// The colors and spacing are drawn from the pinned hud/assets/tokens.css.
using System;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;

internal static class ControlForm {
    static Brush ColorBrush(string value) {
        return (Brush)new BrushConverter().ConvertFromString(value);
    }

    [STAThread]
    public static void Main() {
        var window = new Window {
            Title = "语音测试画布",
            Width = 438, Height = 348, ResizeMode = ResizeMode.NoResize,
            WindowStartupLocation = WindowStartupLocation.CenterScreen,
            FontFamily = new FontFamily("Microsoft YaHei UI"), FontSize = 16,
            Background = ColorBrush("#F1F5F9"), Foreground = ColorBrush("#102544")
        };
        var layout = new StackPanel { Margin = new Thickness(24) };
        var heading = new TextBlock { Text="临时画布", FontSize=24, FontWeight=FontWeights.SemiBold };
        var title = new TextBox { Text="未命名", MinHeight=44, Padding=new Thickness(10,7,10,7),
            BorderBrush=ColorBrush("#D5DFEA"), Foreground=window.Foreground };
        AutomationProperties.SetName(title,"标题");
        var label = new Label { Content="标题", Target=title, Margin=new Thickness(0,16,0,4), Padding=new Thickness(0) };
        var grid = new CheckBox { Content="网格", IsChecked=false,
            VerticalContentAlignment=VerticalAlignment.Center, Margin=new Thickness(0,16,0,16) };
        AutomationProperties.SetName(grid,"网格");
        var count = new TextBlock { Foreground=ColorBrush("#49607A"), FontSize=14 };
        var preview = new TextBlock { Margin=new Thickness(0,16,0,0), Foreground=ColorBrush("#1559BC"),
            FontSize=18, TextTrimming=TextTrimming.CharacterEllipsis };
        int edits=0, toggles=0;
        Action refresh = delegate {
            count.Text=String.Format("标题编辑 {0} 次 · 网格切换 {1} 次", edits, toggles);
            preview.Text=String.Format("{0}   ·   {1}", title.Text, grid.IsChecked==true ? "网格已打开" : "网格已关闭");
        };
        title.TextChanged+=delegate { ++edits; refresh(); };
        grid.Checked+=delegate { ++toggles; refresh(); };
        grid.Unchecked+=delegate { ++toggles; refresh(); };
        foreach (var child in new UIElement[] {heading, label, title, grid, count, preview}) {
            layout.Children.Add(child);
        }
        refresh();
        window.Content=layout;
        new Application().Run(window);
    }
}
