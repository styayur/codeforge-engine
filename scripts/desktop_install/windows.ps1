# Installs the published NSIS desktop installers on a clean Windows runner and records
# install, upgrade, launch, one UI interaction and uninstall. Signature status is
# recorded, never asserted: the published assets are unsigned and no key is used here.
param(
    [Parameter(Mandatory)] [string] $FromTag,
    [Parameter(Mandatory)] [string] $ToTag,
    [Parameter(Mandatory)] [string] $OutDir
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing

$Product = 'CodeForge Engine'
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
    gh release download $Tag --repo $env:GITHUB_REPOSITORY --pattern '*_x64-setup.exe' --pattern 'checksums.txt' --dir $dir --clobber
    if ($LASTEXITCODE -ne 0) { throw "download $Tag failed" }
    $setup = Get-ChildItem $dir -Filter '*_x64-setup.exe' | Select-Object -First 1
    $pattern = "^([0-9a-f]{64})\s+\*?$([regex]::Escape($setup.Name))$"
    $line = Get-Content (Join-Path $dir 'checksums.txt') | Where-Object { $_ -match $pattern } | Select-Object -First 1
    if (-not $line -or $line -notmatch $pattern) { throw "$($setup.Name) missing from $Tag checksums.txt" }
    $expected = $Matches[1]
    $actual = (Get-FileHash -Algorithm SHA256 $setup.FullName).Hash.ToLowerInvariant()
    if ($actual -ne $expected) { throw "$($setup.Name) SHA-256 $actual does not match published $expected" }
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
    $fieldCondition = [System.Windows.Automation.OrCondition]::new(
        [System.Windows.Automation.PropertyCondition]::new($Auto::ControlTypeProperty, [System.Windows.Automation.ControlType]::Edit),
        [System.Windows.Automation.PropertyCondition]::new($Auto::ControlTypeProperty, [System.Windows.Automation.ControlType]::ComboBox))
    $script:seen = @()
    $script:locator = $null
    # The Folder field is created after the dialog window appears, so a single enumeration can miss it.
    $folder = try {
        Wait-Until {
            $fields = @($dialog.FindAll($Tree::Descendants, $fieldCondition))
            $script:seen = $fields | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''):$($_.Current.Name):$($_.Current.AutomationId)" }
            $match = $fields | Where-Object { $_.Current.Name -like 'Folder*' -or $_.Current.AutomationId -eq '1152' } |
                Sort-Object { $_.Current.ControlType -ne [System.Windows.Automation.ControlType]::Edit } | Select-Object -First 1
            if ($match) { $script:locator = "uia:$($match.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''):$($match.Current.AutomationId)"; $match }
        } 20 'Folder field'
    } catch { $null }
    if (-not $folder) {
        $focused = $Auto::FocusedElement
        if ($focused -and $focused.Current.ControlType -eq [System.Windows.Automation.ControlType]::Edit -and $focused.Current.ProcessId -eq $dialog.Current.ProcessId) {
            $folder = $focused
            $script:locator = 'focused-edit-in-dialog-process'
        }
    }
    if (-not $folder) { throw "folder field not found; fields: $($script:seen -join ', ')" }
    $folder.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue($Path)
    $okCondition = [System.Windows.Automation.PropertyCondition]::new($Auto::AutomationIdProperty, '1')
    $ok = Wait-Until { $dialog.FindFirst($Tree::Descendants, $okCondition) } 20 'Select Folder button'
    $ok.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    $name = Split-Path -Leaf $Path
    $null = Wait-Until { (Find-Named $App.Root $name) -and (Find-Named $App.Root 'Languages') } 90 'workspace summary'
    Save-Screenshot 'interaction-open-repository'
    Step 'interaction' @{ action = 'Open Repository button -> native folder dialog -> open_workspace'; folder_field_locator = $script:locator; workspace_heading_rendered = $name; languages_section_rendered = $true }
}

function Get-TreeDigest([string] $Path) {
    $lines = Get-ChildItem -Recurse -Force -File $Path | Sort-Object FullName | ForEach-Object {
        "$($_.FullName.Substring($Path.Length)) $((Get-FileHash -Algorithm SHA256 $_.FullName).Hash)"
    }
    $bytes = [Text.Encoding]::UTF8.GetBytes(($lines -join "`n"))
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
}

try {
    $fromSetup = Get-Installer $FromTag
    $toSetup = Get-Installer $ToTag

    $old = Install-Silently $fromSetup $FromTag
    $app = Start-App $old 'from'
    Stop-App $app
    $dataDir = Join-Path $env:LOCALAPPDATA $Identifier
    $sentinel = Join-Path $dataDir 'upgrade-sentinel.txt'
    New-Item -ItemType Directory -Force -Path $dataDir | Out-Null
    Set-Content -Path $sentinel -Value 'kept across upgrade'

    $new = Install-Silently $toSetup $ToTag
    $entries = @(Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall', 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue |
        ForEach-Object { Get-ItemProperty $_.PSPath } | Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq $Product })
    Step 'upgrade' @{ from = $FromTag; to = $ToTag; same_install_dir = ($old.Dir -eq $new.Dir); uninstall_entries = $entries.Count; sentinel_kept = (Test-Path $sentinel) }
    if ($entries.Count -ne 1) { throw "expected one uninstall entry after upgrade, found $($entries.Count)" }

    $fixture = Join-Path $Work 'cf-desktop-fixture'
    New-Item -ItemType Directory -Force -Path (Join-Path $fixture 'src') | Out-Null
    Set-Content -Path (Join-Path $fixture 'Cargo.toml') -Value "[package]`nname = `"cf-desktop-fixture`"`nversion = `"0.1.0`"`nedition = `"2021`"`n"
    Set-Content -Path (Join-Path $fixture 'src\lib.rs') -Value "pub fn add(a: i32, b: i32) -> i32 {`n    a + b`n}`n"
    $before = Get-TreeDigest $fixture
    $app = Start-App $new 'to'
    Open-Repository $app $fixture
    Stop-App $app
    Step 'workspace' @{ fixture_tree_unchanged_by_open = ((Get-TreeDigest $fixture) -eq $before) }

    $process = Start-Process -FilePath $new.Uninstaller -ArgumentList '/S' -PassThru -Wait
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
    Save-Record
}
