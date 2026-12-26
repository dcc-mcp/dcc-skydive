// Typed PowerPoint document operations only. The Rust host owns the exact DCC-CUA lease.
// No launch, Save, SendKeys, macro evaluation, UI navigation or application shutdown.
using System;
using System.Collections.Generic;
using System.Drawing.Text;
using System.Globalization;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Web.Script.Serialization;

public static class DccSkyDivePowerPoint
{
    private static readonly JavaScriptSerializer Json = new JavaScriptSerializer();
    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);

    public sealed class Request
    {
        public long hwnd { get; set; }
        public uint pid { get; set; }
        public string scope { get; set; }
        public string font { get; set; }
        public string expected { get; set; }
        public bool apply { get; set; }
    }

    private static void Check(bool ok, string error)
    {
        if (!ok) throw new InvalidOperationException(error);
    }

    private static string Digest(string value)
    {
        using (var hash = SHA256.Create())
            return Convert.ToBase64String(hash.ComputeHash(Encoding.UTF8.GetBytes(value)));
    }


    [DllImport("user32.dll")]
    private static extern IntPtr GetAncestor(IntPtr window,uint flag);
    private static int GetHwnd(object o) {
        int h = ((Microsoft.Office.Interop.PowerPoint.DocumentWindow)o).HWND;
        IntPtr root=GetAncestor(new IntPtr(h),2);

        return unchecked((int)root.ToInt64());
    }
    private static void MatchWindow(dynamic window, Request request)
    {
        long handle = unchecked((uint)GetHwnd(window));
        uint pid;
        Check(handle == request.hwnd && GetWindowThreadProcessId(new IntPtr(handle), out pid) != 0 &&
              pid == request.pid && pid > 0, "window_changed");
    }

    private static object Run(Request request)
    {
        Check(request.font != null && request.font.Length > 0 && request.font.Length <= 80, "invalid_font");
        var installed = new InstalledFontCollection();
        string family = null;
        foreach(var f in installed.Families)
            if (String.Equals(f.Name, request.font, StringComparison.OrdinalIgnoreCase) ||
                String.Equals(f.GetName(1033), request.font, StringComparison.OrdinalIgnoreCase) ||
                String.Equals(f.GetName(2052), request.font, StringComparison.OrdinalIgnoreCase))
            { family = f.GetName(1033); break; }
        Check(family != null, "font_not_installed");
        dynamic app = Marshal.GetActiveObject("PowerPoint.Application");
        dynamic win = null;
        foreach (dynamic w in app.Windows)
            if (unchecked((uint)GetHwnd(w)) == request.hwnd) { win = w; break; }
        Check(win != null, "window_unavailable");
        MatchWindow(win,request);
        dynamic pres = win.Presentation;
        Check((int)pres.ReadOnly == 0, "read_only");
        dynamic slide = win.View.Slide;
        int slideId = (int)slide.SlideID;
        var ranges = new List<dynamic>();
        var fingerprint = new StringBuilder();
        fingerprint.Append((string)pres.FullName).Append('|').Append(slideId).Append('|').Append(request.scope);
        if (request.scope == "selection") {
            dynamic selection = win.Selection;
            Check((int)selection.Type == 3 && (int)selection.TextRange.Length > 0, "select_text");
            Check((int)selection.ShapeRange.Count == 1, "select_text");
            fingerprint.Append('|').Append((int)selection.ShapeRange[1].Id);
            ranges.Add(selection.TextRange);
        } else if (request.scope == "title") {
            Check((int)slide.Shapes.HasTitle != 0, "no_title");
            fingerprint.Append('|').Append((int)slide.Shapes.Title.Id);
            ranges.Add(slide.Shapes.Title.TextFrame.TextRange);
        } else {
            Check(request.scope == "slide", "invalid_scope");
            foreach (dynamic shape in slide.Shapes)
                if ((int)shape.HasTextFrame != 0 && (int)shape.TextFrame.HasText != 0) {
                    fingerprint.Append('|').Append((int)shape.Id);
                    ranges.Add(shape.TextFrame.TextRange);
                }
        }
        Check(ranges.Count > 0 && ranges.Count <= 100, "no_text");
        foreach (dynamic range in ranges) {
            Check((int)range.Length > 0, "no_text");
            fingerprint.Append('|').Append((int)range.Start).Append('|').Append((string)range.Text)
                .Append('|').Append((string)range.Font.Name).Append('|').Append((string)range.Font.NameFarEast);
        }
        string stamp = Digest(fingerprint.ToString());
        if (request.apply) {
            Check(stamp == request.expected, "content_changed");
            MatchWindow(win,request);
            Check((int)win.View.Slide.SlideID == slideId, "slide_changed");
            app.StartNewUndoEntry();
            foreach (dynamic range in ranges) {
                range.Font.Name = family;
                range.Font.NameFarEast = family;
            }
        }
        bool matched = true;
        foreach (dynamic range in ranges) {
            string latin = range.Font.Name;
            string east = range.Font.NameFarEast;
            if (!Equal(latin,family,request.font) || !Equal(east,family,request.font)) matched = false;
        }
        MatchWindow(win,request);
        Check((int)win.View.Slide.SlideID == slideId, "slide_changed");
        return new {ok=true, stamp=stamp, slide=slideId, index=(int)slide.SlideIndex,
            count=ranges.Count, matched=matched, family=family, pid=request.pid, hwnd=request.hwnd};
    }

    private static bool Equal(string a,string b,string c)
    {
        return String.Equals(a,b,StringComparison.OrdinalIgnoreCase)||String.Equals(a,c,StringComparison.OrdinalIgnoreCase);
    }

    [STAThread]
    public static int Main()
    {
        Console.InputEncoding = new UTF8Encoding(false);
        Console.OutputEncoding = new UTF8Encoding(false);
        try {
            var input = Console.ReadLine();
            Check(input != null && input.Length < 4096, "invalid_request");
            Console.WriteLine(Json.Serialize(Run(Json.Deserialize<Request>(input))));
            return 0;
        } catch (Exception ex) {
            string reason = ex is InvalidOperationException ? ex.Message :
                String.Format(CultureInfo.InvariantCulture,"PowerPoint 0x{0:X8}", ex.HResult);
            Console.WriteLine(Json.Serialize(new {ok=false, error=reason}));
            return 1;
        }
    }
}
