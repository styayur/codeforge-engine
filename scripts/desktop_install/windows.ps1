# Installs the published NSIS desktop installers on a clean Windows runner and records
# install, upgrade, launch, one UI interaction and uninstall. Signature status is
# recorded, never asserted: the published assets are unsigned and no key is used here.
param(
    [Parameter(Mandatory)] [string] $FromTag,
    [Parameter(Mandatory)] [string] $ToTag,
    [string] $CandidateDir,
    [Parameter(Mandatory)] [string] $OutDir
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class FolderDialogWin32 {
    delegate bool EnumProc(IntPtr hwnd, IntPtr lParam);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr parent, EnumProc callback, IntPtr lParam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr hwnd, StringBuilder name, int max);
    [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr hwnd);
    [DllImport("user32.dll")] static extern IntPtr GetParent(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr dialog, int id);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessage(IntPtr hwnd, uint msg, IntPtr wParam, string lParam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessage(IntPtr hwnd, uint msg, IntPtr wParam, StringBuilder lParam);
    [DllImport("user32.dll")] static extern IntPtr SendMessage(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);

    static string Class(IntPtr hwnd) { var s = new StringBuilder(256); GetClassName(hwnd, s, s.Capacity); return s.ToString(); }
    static string Label(IntPtr hwnd) { return Class(hwnd) + "#" + GetDlgCtrlID(hwnd); }

    static List<IntPtr> Children(IntPtr parent) {
        var all = new List<IntPtr>();
        EnumChildWindows(parent, (h, l) => { all.Add(h); return true; }, IntPtr.Zero);
        return all;
    }

    public static string[] Describe(IntPtr dialog) {
        var labels = new List<string>();
        foreach (var h in Children(dialog)) labels.Add(Label(h) + "<" + Label(GetParent(h)));
        return labels.ToArray();
    }

    // The Folder field is the visible Edit with control ID 1152; the address bar's ComboBox Edit uses another ID.
    public static Tuple<IntPtr, string> FindFolderEdit(IntPtr dialog) {
        foreach (var h in Children(dialog)) {
            if (Class(h) == "Edit" && GetDlgCtrlID(h) == 1152 && IsWindowVisible(h))
                return Tuple.Create(h, Label(h) + "<" + Label(GetParent(h)));
        }
        return null;
    }

    public static void SetText(IntPtr edit, string text) { SendMessage(edit, 0x000C, IntPtr.Zero, text); }

    public static string GetText(IntPtr edit) {
        int length = (int) SendMessage(edit, 0x000E, IntPtr.Zero, IntPtr.Zero);
        var s = new StringBuilder(length + 1);
        SendMessage(edit, 0x000D, (IntPtr) s.Capacity, s);
        return s.ToString();
    }

    // Posted, not sent, so the script is not blocked while the dialog's modal loop unwinds.
    public static void Click(IntPtr button) { PostMessage(button, 0x00F5, IntPtr.Zero, IntPtr.Zero); }
}
'@

$Product = 'CodeForge Engine'
$script:ActiveDesktop = $null
$Identifier = 'dev.codeforge.engine'
$Welcome = 'Review, transform, verify, and benchmark in one workflow.'
$Work = Join-Path $env:RUNNER_TEMP 'desktop-install'
New-Item -ItemType Directory -Force -Path $Work, $OutDir | Out-Null
$Record = [ordered]@{
    kind = 'desktop_install_windows'
    runner = [ordered]@{ os = (Get-CimInstance Win32_OperatingSystem).Caption; build = [Environment]::OSVersion.Version.ToString() }
    from_tag = $FromTag
    to_tag = $ToTag
    steps = [System.Collections.Generic.List[object]]::new()
}

function Step([string] $Name, [hashtable] $Data) {
    $entry = [ordered]@{ step = $Name }
    foreach ($key in $Data.Keys) { $entry[$key] = $Data[$key] }
    $Record.steps.Add($entry)
    Write-Host "== $Name $($entry | ConvertTo-Json -Compress -Depth 6)"
}

function Save-Record {
    $Record | ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8NoBOM (Join-Path $OutDir 'windows.json')
}

function Wait-Until([scriptblock] $Condition, [int] $Seconds, [string] $What) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    while ([DateTime]::UtcNow -lt $deadline) {
        $value = & $Condition
        if ($value) { return $value }
        Start-Sleep -Milliseconds 500
    }
    throw "timed out after ${Seconds}s waiting for $What"
}

function Get-Installer([string] $Tag) {
    $dir = Join-Path $Work $Tag
    if ($CandidateDir -and $Tag -eq $ToTag) {
        $items = @(Get-ChildItem -LiteralPath $CandidateDir -Filter '*_x64-setup.exe' -File)
        if ($items.Count -ne 1) { throw 'expected exactly one internal installer' }
        $item = $items[0]
        Step 'internal_build' @{ version = $Tag; sha256 = (Get-FileHash -Algorithm SHA256 $item.FullName).Hash; authenticode = "$( (Get-AuthenticodeSignature $item.FullName).Status )" }
        return $item.FullName
    }
    gh release download $Tag --repo $env:GITHUB_REPOSITORY --pattern '*_x64-setup.exe' --pattern 'checksums.txt' --dir $dir --clobber
    if ($LASTEXITCODE -ne 0) { throw "download $Tag failed" }
    $setup = Get-ChildItem $dir -Filter '*_x64-setup.exe' | Select-Object -First 1
    $pattern = "^([0-9a-f]{64})\s+\*?$([regex]::Escape($setup.Name))$"
    $line = Get-Content (Join-Path $dir 'checksums.txt') | Where-Object { $_ -match $pattern } | Select-Object -First 1
    if (-not $line -or $line -notmatch $pattern) { throw "$($setup.Name) missing from $Tag checksums.txt" }
    $expected = $Matches[1]
    $actual = (Get-FileHash -Algorithm SHA256 $setup.FullName).Hash.ToLowerInvariant()
    if ($actual -ne $expected) { throw "$($setup.Name) SHA-256 $actual does not match published $expected" }
    if ($setup.Name -like 'ergondesu_*') {
        gh attestation verify $setup.FullName --repo $env:GITHUB_REPOSITORY --source-ref "refs/tags/$Tag" | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "invalid provenance for $Tag" }
    }
    $signature = Get-AuthenticodeSignature $setup.FullName
    Step 'download' @{ tag = $Tag; asset = $setup.Name; sha256 = $actual; checksum_matches_release = $true; authenticode = "$($signature.Status)" }
    $setup.FullName
}

function Get-UninstallEntry {
    Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall', 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue |
        ForEach-Object { Get-ItemProperty $_.PSPath } |
        Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq $Product } |
        Select-Object -First 1
}

function Install-Silently([string] $Setup, [string] $Tag) {
    $process = Start-Process -FilePath $Setup -ArgumentList '/S' -PassThru -Wait
    if ($process.ExitCode -ne 0) { throw "installer for $Tag exited with $($process.ExitCode)" }
    $entry = Wait-Until { Get-UninstallEntry | Where-Object { $_.DisplayVersion -eq $Tag.TrimStart('v') } } 120 "uninstall entry for $Tag"
    $installDir = Split-Path -Parent ($entry.UninstallString.Trim('"'))
    $exe = Get-ChildItem $installDir -Filter '*.exe' | Where-Object { $_.Name -notlike 'uninstall*' } | Select-Object -First 1
    if (-not $exe) { throw "no application executable in $installDir" }
    $signature = Get-AuthenticodeSignature $exe.FullName
    Step 'install' @{
        tag = $Tag; installer_exit = $process.ExitCode; display_version = $entry.DisplayVersion
        hive = ($entry.PSPath -replace '^.*::', '' -replace '\\.*$', ''); install_dir_under_localappdata = $installDir.StartsWith($env:LOCALAPPDATA, 'OrdinalIgnoreCase')
        executable = $exe.Name; executable_sha256 = (Get-FileHash -Algorithm SHA256 $exe.FullName).Hash.ToLowerInvariant()
        product_version = $exe.VersionInfo.ProductVersion; authenticode = "$($signature.Status)"
    }
    @{ Dir = $installDir; Exe = $exe.FullName; Uninstaller = $entry.UninstallString.Trim('"') }
}

function Save-Screenshot([string] $Name) {
    $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bitmap = [System.Drawing.Bitmap]::new($bounds.Width, $bounds.Height)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size)
    $bitmap.Save((Join-Path $OutDir "$Name.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $graphics.Dispose(); $bitmap.Dispose()
}

$Tree = [System.Windows.Automation.TreeScope]
$Auto = [System.Windows.Automation.AutomationElement]

function Find-Named($Root, [string] $Name) {
    $condition = [System.Windows.Automation.PropertyCondition]::new($Auto::NameProperty, $Name)
    $Root.FindFirst($Tree::Descendants, $condition)
}

function Start-App([hashtable] $Install, [string] $Label) {
    $process = Start-Process -FilePath $Install.Exe -PassThru
    $script:ActiveDesktop = $process
    $window = Wait-Until {
        $process.Refresh()
        if ($process.HasExited) { throw "application exited with code $($process.ExitCode)" }
        if ($process.MainWindowHandle -ne 0 -and $process.MainWindowTitle -eq $Product) { $process.MainWindowHandle }
    } 90 'main window'
    $root = $Auto::FromHandle($window)
    $null = Wait-Until { Find-Named $root $Welcome } 90 'rendered welcome heading'
    Save-Screenshot "launch-$Label"
    Step 'launch' @{ label = $Label; window_title = $process.MainWindowTitle; welcome_heading_rendered = $true; webview_data_dir_exists = (Test-Path (Join-Path $env:LOCALAPPDATA $Identifier)) }
    @{ Process = $process; Root = $root }
}

function Stop-App($App) {
    if (-not $App.Process.HasExited) {
        $null = $App.Process.CloseMainWindow()
        if (-not $App.Process.WaitForExit(15000)) { $App.Process.Kill(); $null = $App.Process.WaitForExit(15000) }
    }
}

function Open-Repository($App, [string] $Path) {
    $button = Wait-Until { Find-Named $App.Root 'Open Repository' } 30 'Open Repository button'
    $button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    # The dialog is owned by the main window, so UIA exposes it beneath that window rather than at the desktop root.
    $dialogCondition = [System.Windows.Automation.AndCondition]::new(
        [System.Windows.Automation.PropertyCondition]::new($Auto::NameProperty, 'Open repository'),
        [System.Windows.Automation.PropertyCondition]::new($Auto::ControlTypeProperty, [System.Windows.Automation.ControlType]::Window))
    $dialog = Wait-Until {
        $owned = $App.Root.FindFirst($Tree::Descendants, $dialogCondition)
        if ($owned) { $owned } else { $Auto::RootElement.FindFirst($Tree::Children, $dialogCondition) }
    } 60 'native folder dialog'
    # The Folder field and Select Folder button are classic Win32 controls the managed UIA tree does not expose,
    # so they are addressed through the dialog's own window handle.
    $hwnd = [IntPtr] $dialog.Current.NativeWindowHandle
    $script:found = $null
    $null = try { Wait-Until { $script:found = [FolderDialogWin32]::FindFolderEdit($hwnd); $script:found } 20 'Folder field' } catch { $null }
    if (-not $script:found) { throw "folder field not found; child windows: $([FolderDialogWin32]::Describe($hwnd) -join ', ')" }
    $edit = $script:found.Item1
    [FolderDialogWin32]::SetText($edit, $Path)
    $readBack = [FolderDialogWin32]::GetText($edit)
    if ($readBack -ne $Path) { throw "folder field reads back '$readBack' after setting '$Path'" }
    $ok = [FolderDialogWin32]::GetDlgItem($hwnd, 1)
    if ($ok -eq [IntPtr]::Zero) { throw "Select Folder button (control 1) not found" }
    [FolderDialogWin32]::Click($ok)
    $null = Wait-Until { -not ([FolderDialogWin32]::IsWindow($hwnd)) } 30 'folder dialog to close'
    $name = Split-Path -Leaf $Path
    $null = Wait-Until { (Find-Named $App.Root $name) -and (Find-Named $App.Root 'Languages') } 90 'workspace summary'
    Save-Screenshot 'interaction-open-repository'
    Step 'interaction' @{ action = 'Open Repository button -> native folder dialog -> open_workspace'; folder_field = "win32:$($script:found.Item2)"; folder_field_read_back_matches = $true; dialog_closed = $true; workspace_heading_rendered = $name; languages_section_rendered = $true }
}

function Get-TreeDigest([string] $Path) {
    $lines = Get-ChildItem -Recurse -Force -File $Path | Sort-Object FullName | ForEach-Object {
        "$($_.FullName.Substring($Path.Length)) $((Get-FileHash -Algorithm SHA256 $_.FullName).Hash)"
    }
    $bytes = [Text.Encoding]::UTF8.GetBytes(($lines -join "`n"))
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
}

try {
    if ($FromTag -eq $ToTag) { throw 'upgrade requires distinct tags' }
    $fromSetup = Get-Installer $FromTag
    $toSetup = Get-Installer $ToTag
    $env:GH_TOKEN = $null

    if ((Split-Path -Leaf $fromSetup) -like 'ergondesu_*') { $Product = 'Ergondesu' }
    $old = Install-Silently $fromSetup $FromTag
    $app = Start-App $old 'from'
    Stop-App $app
    $dataDir = Join-Path $env:LOCALAPPDATA $Identifier
    $sentinel = Join-Path $dataDir 'upgrade-sentinel.txt'
    New-Item -ItemType Directory -Force -Path $dataDir | Out-Null
    Set-Content -Path $sentinel -Value 'kept across upgrade'
    $sentinelHash = (Get-FileHash -LiteralPath $sentinel -Algorithm SHA256).Hash

    $modern = $CandidateDir -or ((Split-Path -Leaf $toSetup) -like 'ergondesu_*')
    $Product = if ($modern) { 'Ergondesu' } else { 'CodeForge Engine' }
    $new = Install-Silently $toSetup $ToTag
    $entries = @(Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall', 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue |
        ForEach-Object { Get-ItemProperty $_.PSPath } | Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -in @('CodeForge Engine', 'Ergondesu') })
    Step 'upgrade' @{ from = $FromTag; to = $ToTag; same_install_dir = ($old.Dir -eq $new.Dir); uninstall_entries = $entries.Count; sentinel_kept = (Test-Path $sentinel) }
    if ($new.Dir -ne $old.Dir) { throw 'upgrade changed install directory' }
    if ($entries.Count -ne 1) { throw "expected one uninstall entry after upgrade, found $($entries.Count)" }

    if (-not (Test-Path -LiteralPath $sentinel)) { throw 'upgrade lost user data' }
    if ((Get-FileHash -LiteralPath $sentinel -Algorithm SHA256).Hash -ne $sentinelHash) { throw 'upgrade changed user data' }
    $fixture = Join-Path $Work 'cf-desktop-fixture-示例'
    if ($modern) { $fixture = Join-Path $fixture ('工程路径' * 40) }
    New-Item -ItemType Directory -Force -Path (Join-Path $fixture 'src') | Out-Null
    Set-Content -Path (Join-Path $fixture 'Cargo.toml') -Value "[package]`nname = `"cf-desktop-fixture`"`nversion = `"0.1.0`"`nedition = `"2021`"`n"
    Set-Content -Path (Join-Path $fixture 'src\lib.rs') -Value "pub fn add(a: i32, b: i32) -> i32 {`n    a + b`n}`n"
    $before = Get-TreeDigest $fixture
    $app = Start-App $new 'to'
    Open-Repository $app $fixture
    if ($modern) {
        $null = Wait-Until { Find-Named $app.Root $fixture } 30 'display path without verbatim prefix'
        Step 'path_display' @{ conventional_path = $true }
    }
    Stop-App $app
    if ((Get-TreeDigest $fixture) -ne $before) { throw 'open modified fixture' }
    Step 'workspace' @{ fixture_tree_unchanged_by_open = ((Get-TreeDigest $fixture) -eq $before) }

    $process = Start-Process -FilePath $new.Uninstaller -ArgumentList '/S' -PassThru -Wait
    if ($process.ExitCode -ne 0) { throw "uninstaller exited with $($process.ExitCode)" }
    $null = Wait-Until { -not (Get-UninstallEntry) -and -not (Test-Path $new.Exe) } 120 'uninstall to finish'
    Step 'uninstall' @{ uninstaller_exit = $process.ExitCode; uninstall_entry_removed = $true; executable_removed = $true; install_dir_remaining = (Test-Path $new.Dir); webview_data_dir_remaining = (Test-Path $dataDir) }
    $Record.outcome = 'pass'
}
catch {
    $Record.outcome = 'fail'
    $Record.error = "$_"
    try { Save-Screenshot 'failure' } catch { Write-Host "screenshot failed: $_" }
    throw
}
finally {
    if ($null -ne $script:ActiveDesktop -and -not $script:ActiveDesktop.HasExited) {
        Stop-App @{ Process = $script:ActiveDesktop }
    }
    Save-Record
}
