# No clipboard access or focus changes. Checks hotkey ownership and CPU drawing.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class HotkeyProbe {
  [DllImport("user32.dll",SetLastError=true)]
  public static extern bool RegisterHotKey(IntPtr hwnd, int id, uint modifiers, uint key);
  [DllImport("user32.dll")]
  public static extern bool UnregisterHotKey(IntPtr hwnd, int id);
}
'@
$f = New-Object Windows.Forms.Form
try {
    $f.ClientSize = [Drawing.Size]::new(720,420)
    $f.FormBorderStyle = 'None'
    $hwnd = $f.Handle
    $monitor = [Windows.Forms.Screen]::FromPoint([Windows.Forms.Cursor]::Position)
    "Displays: $([Windows.Forms.Screen]::AllScreens.Count), cursor work area: $($monitor.WorkingArea)"
    $registered = [HotkeyProbe]::RegisterHotKey($hwnd,1,0x4006,0x56)
    "Ctrl+Shift+V available: $registered"
    if ($registered) {
        $again = [HotkeyProbe]::RegisterHotKey($hwnd,2,0x4006,0x56)
        $err = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
        "Duplicate registration: $again (error $err)"
    }
    $bmp = [Drawing.Bitmap]::new(720,420)
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $f.DrawToBitmap($bmp,$f.ClientRectangle)
    "Hidden CPU paint: $($timer.Elapsed.TotalMilliseconds) ms"
    $bmp.Dispose()
} finally {
    foreach ($id in 1,2) { [void][HotkeyProbe]::UnregisterHotKey($hwnd,$id) }
    $f.Dispose()
}
