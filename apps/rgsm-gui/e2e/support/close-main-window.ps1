param([Parameter(Mandatory)][uint32]$ProcessId)

$ErrorActionPreference = 'Stop'

# Process.CloseMainWindow can pick a small, untitled WebView helper window.
# Only close the configured window owned by this test's desktop process.
Add-Type -Namespace RgsmTest -Name Windows -MemberDefinition @'
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, IntPtr className, string title);
    [DllImport("user32.dll")]
    public static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);
    [DllImport("user32.dll")]
    public static extern bool PostMessage(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll")]
    public static extern bool IsWindow(IntPtr window);
'@

$config = Get-Content -LiteralPath "$PSScriptRoot/../../src-tauri/tauri.conf.json" -Raw | ConvertFrom-Json
$title = ($config.app.windows | Where-Object label -eq 'main').title
if (!$title) { throw 'Missing main window title' }
$window = [IntPtr]::Zero
[uint32]$owner = 0
do {
    $window = [RgsmTest.Windows]::FindWindowEx(0, $window, 0, $title)
    if ($window -eq [IntPtr]::Zero) { throw "No main window for process $ProcessId" }
    [void][RgsmTest.Windows]::GetWindowThreadProcessId($window, [ref]$owner)
} until ($owner -eq $ProcessId)

$WM_CLOSE = 0x0010
if (![RgsmTest.Windows]::PostMessage($window, $WM_CLOSE, 0, 0)) { throw 'WM_CLOSE failed' }
$elapsed = [Diagnostics.Stopwatch]::StartNew()
while ([RgsmTest.Windows]::IsWindow($window)) {
    if ($elapsed.Elapsed.TotalSeconds -gt 10) { throw 'The main window was not destroyed' }
    Start-Sleep -Milliseconds 25
}
