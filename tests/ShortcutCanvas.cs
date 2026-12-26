// Local-only shortcut acceptance. Processes routed events on this window, never global hooks.
using System;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Automation;

internal static class ShortcutCanvas {
    [STAThread]
    static void Main() {
        var body = new StackPanel { Margin = new Thickness(24) };
        var window = new Window { Title = "DCC SkyDive | Shortcut Canvas", Left = 372, Top = 22,
            Width = 464, Height = 296, Background = new SolidColorBrush(Color.FromRgb(20,35,56)),
            Foreground = Brushes.White, FontSize = 18, Content = body };
        body.Children.Add(new TextBlock {Text="DCC SkyDive   /   Keyboard and pointer", FontSize=18});
        var edit = new TextBox { Text="Select this text", Height=42, Margin=new Thickness(0,16,0,12) };
        AutomationProperties.SetName(edit,"Sample");
        body.Children.Add(edit);
        var keys = new TextBlock {Text="Ready",FontSize=14,MaxHeight=76,Foreground=Brushes.Aquamarine,TextWrapping=TextWrapping.Wrap};
        body.Children.Add(keys);
        var pointer = new TextBlock {Text="Pointer",FontSize=14,Margin=new Thickness(0,6,0,0)};
        body.Children.Add(pointer);
        string log="";
        Action<string> report = delegate(string s) {
            while (log.Split('\n').Length > 4) log=log.Substring(log.IndexOf('\n')+1);
            log+=s+"\n";
            keys.Text=log;
        };
        window.PreviewKeyDown += delegate(object src, KeyEventArgs e) {
            var key=e.Key==Key.System?e.SystemKey:e.Key;
            if (!e.IsRepeat && key != Key.LeftShift && key != Key.RightShift
                && key != Key.LeftCtrl && key != Key.RightCtrl && key != Key.LeftAlt && key != Key.RightAlt) {
                var win = Keyboard.IsKeyDown(Key.LWin) || Keyboard.IsKeyDown(Key.RWin);
                report("DOWN    " + (win ? "Win + " : "") + (Keyboard.Modifiers==ModifierKeys.None ? "" : Keyboard.Modifiers+" + ") + key);
            }
        };
        window.PreviewKeyUp += delegate(object src, KeyEventArgs e) {
            if (e.Key==Key.LWin || e.Key==Key.RWin) report("UP         Windows");
            if (Keyboard.Modifiers==ModifierKeys.None && !Keyboard.IsKeyDown(Key.LWin) && !Keyboard.IsKeyDown(Key.RWin)) report("UP         Released");
        };
        window.PreviewMouseDown += delegate(object src, MouseButtonEventArgs e) { pointer.Text="Down    "+Keyboard.Modifiers+" "+e.ChangedButton+" × "+e.ClickCount; };
        window.PreviewMouseUp += delegate(object src, MouseButtonEventArgs e) { pointer.Text+="   /   Up "+e.GetPosition(window).ToString(); };
        window.PreviewMouseWheel += delegate(object src, MouseWheelEventArgs e) { pointer.Text="Wheel    "+Keyboard.Modifiers+"   "+e.Delta; };
        window.Loaded += delegate { edit.Focus(); };
        new Application().Run(window);
    }
}
