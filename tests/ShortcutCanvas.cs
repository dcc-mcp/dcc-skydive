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
        var window = new Window { Title = "DCC Buddy | Shortcut Canvas", Left = 364, Top = 72,
            Width = 600, Height = 440, Background = new SolidColorBrush(Color.FromRgb(20,35,56)),
            Foreground = Brushes.White, FontSize = 18, Content = body };
        body.Children.Add(new TextBlock {Text="DCC Buddy   /   Keyboard and pointer", FontSize=23});
        var edit = new TextBox { Text="Select this text", Height=42, Margin=new Thickness(0,16,0,12) };
        AutomationProperties.SetName(edit,"Sample");
        body.Children.Add(edit);
        var keys = new TextBlock {Text="Ready",FontSize=17,Foreground=Brushes.Aquamarine,TextWrapping=TextWrapping.Wrap};
        body.Children.Add(keys);
        var pointer = new TextBlock {Text="Pointer",Margin=new Thickness(0,14,0,0)};
        body.Children.Add(pointer);
        string log="";
        Action<string> report = delegate(string s) {
            if (log.Length>360) log=log.Substring(log.IndexOf('\n')+1);
            log+=s+"\n";
            keys.Text=log;
        };
        window.PreviewKeyDown += delegate(object src, KeyEventArgs e) {
            var key=e.Key==Key.System?e.SystemKey:e.Key;
            if (!e.IsRepeat && !key.ToString().StartsWith("Left") && !key.ToString().StartsWith("Right") && key!=Key.LWin)
                report("DOWN    " + Keyboard.Modifiers + " + " + key);
        };
        window.PreviewKeyUp += delegate(object src, KeyEventArgs e) {
            if (Keyboard.Modifiers==ModifierKeys.None) report("UP         Released");
        };
        window.PreviewMouseDown += delegate(object src, MouseButtonEventArgs e) { pointer.Text="Down    "+Keyboard.Modifiers+" "+e.ChangedButton+" × "+e.ClickCount; };
        window.PreviewMouseUp += delegate(object src, MouseButtonEventArgs e) { pointer.Text+="   /   Up "+e.GetPosition(window).ToString(); };
        window.PreviewMouseWheel += delegate(object src, MouseWheelEventArgs e) { pointer.Text="Wheel    "+e.Delta; };
        window.Loaded += delegate { edit.Focus(); };
        new Application().Run(window);
    }
}
