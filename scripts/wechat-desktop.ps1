$ErrorActionPreference='Stop'
Add-Type -AssemblyName PresentationFramework
$proc=New-Object System.Diagnostics.Process
$proc.StartInfo.FileName="$env:WINDIR\System32\wsl.exe"
$proc.StartInfo.Arguments='-d Ubuntu --exec /usr/local/bin/wechat-desktop'
$proc.StartInfo.UseShellExecute=$false
$proc.StartInfo.RedirectStandardOutput=$true
$proc.StartInfo.RedirectStandardInput=$true
$proc.StartInfo.CreateNoWindow=$true
[void]$proc.Start()
try {
$win=New-Object Windows.Window
$win.Title='Linux 微信 · 正在连接'
$win.SizeToContent='WidthAndHeight'
$win.WindowStartupLocation='CenterScreen'
$win.ResizeMode='CanMinimize'
$pic=New-Object Windows.Controls.Image
$pic.Width=[Math]::Min(1280,[Math]::Min([Windows.SystemParameters]::WorkArea.Width-60,([Windows.SystemParameters]::WorkArea.Height-100)*1.6))
$pic.Height=$pic.Width/1.6
$pic.Focusable=$true
$panel=New-Object Windows.Controls.StackPanel
$restore=New-Object Windows.Controls.Button
$restore.Content='恢复微信窗口（黑屏时点这里）'
$restore.Height=28
$restore.Focusable=$false
$restore.Add_Click({Send-DesktopEvent 'restore';[void]$pic.Focus()})
[void]$panel.Children.Add($restore)
[void]$panel.Children.Add($pic)
$win.Content=$panel
$win.Add_Loaded({[void]$pic.Focus()})
$win.Add_Deactivated({Send-DesktopEvent 'release'})
function Send-DesktopEvent([string]$line) {
 try {if (!$proc.HasExited) {$proc.StandardInput.WriteLine($line);$proc.StandardInput.Flush()}} catch [IO.IOException] {return}
}
function Send-DesktopMouse($e,$action,$button) {
 $pt=$e.GetPosition($pic)
 $x=[math]::Min(1279,[math]::Max(0,[math]::Floor($pt.X*1280/$pic.Width)))
 $y=[math]::Min(799,[math]::Max(0,[math]::Floor($pt.Y*800/$pic.Height)))
 Send-DesktopEvent "$action $x $y $button"
}
$drag=[Diagnostics.Stopwatch]::StartNew()
$pic.Add_LostMouseCapture({Send-DesktopEvent 'release'})
$pic.Add_MouseDown({param($s,$e) if($e.ChangedButton -notin 'Left','Right'){return}
 [void]$pic.Focus();[void]$pic.CaptureMouse();Send-DesktopMouse $e down $(if($e.ChangedButton -eq 'Right'){3}else{1})})
$pic.Add_MouseUp({param($s,$e) if($e.ChangedButton -notin 'Left','Right'){return}
 Send-DesktopMouse $e up $(if($e.ChangedButton -eq 'Right'){3}else{1});if($e.LeftButton -eq 'Released' -and $e.RightButton -eq 'Released'){$pic.ReleaseMouseCapture()}})
$pic.Add_MouseMove({param($s,$e) if($pic.IsMouseCaptured -and $drag.ElapsedMilliseconds -ge 35){$drag.Restart();Send-DesktopMouse $e move 1}})
$pic.Add_MouseWheel({param($s,$e) Send-DesktopMouse $e click $(if($e.Delta -gt 0){4}else{5})})
$win.Add_PreviewKeyDown({param($s,$e)
 $k=$e.Key.ToString()
 $mod=[Windows.Input.Keyboard]::Modifiers
 if($k -eq 'Enter'){$k='Return'}
 if($k -eq 'Return' -and $mod -ne 'None'){
   if($mod -eq 'Shift'){Send-DesktopEvent 'key shift+Return'}
   $e.Handled=$true
   return
 }
 if($k -eq 'Back'){$k='BackSpace'}
 if($mod -eq 'None' -and $k -match '^(Return|BackSpace|Tab|Escape|Up|Down|Left|Right|Delete|Home|End)$'){Send-DesktopEvent "key $k";$e.Handled=$true}
 if($k -eq 'A' -and [Windows.Input.Keyboard]::Modifiers -eq 'Control'){Send-DesktopEvent 'key ctrl+a';$e.Handled=$true}
})
$win.Add_TextInput({param($s,$e) if($e.Text){Send-DesktopEvent ('text '+[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($e.Text)))}})
$timer=New-Object Windows.Threading.DispatcherTimer
$timer.Interval=[TimeSpan]::FromMilliseconds(50)
$script:line=$proc.StandardOutput.ReadLineAsync()
$timer.Add_Tick({
 if(!$script:line.IsCompleted){return}
 try {
 if($script:line.IsFaulted){throw "Disconnected"}
 $data=$script:line.Result
 if(!$data -or $data -eq 'Desktop or automation busy'){$timer.Stop();[void][Windows.MessageBox]::Show('无法连接。请检查服务是否运行，或先关闭已打开的查看窗口。');$win.Close();return}
 $stream=[IO.MemoryStream]::new([Convert]::FromBase64String($data))
 try {
 $img=New-Object Windows.Media.Imaging.BitmapImage
 $img.BeginInit();$img.CacheOption='OnLoad';$img.StreamSource=$stream;$img.EndInit()
 } finally {$stream.Dispose()}
 $pic.Source=$img
 $win.Title='Linux 微信 · 手动操作（关闭此窗口恢复自动化）'
 $script:line=$proc.StandardOutput.ReadLineAsync()
 } catch {$timer.Stop();$win.Close()}
})
$timer.Start()
[void]$win.ShowDialog()
} finally {
 if($timer){$timer.Stop()}
 try {$proc.StandardInput.Close()} catch {}
 try {$proc.StandardOutput.Close()} catch {}
 try {if(!$proc.WaitForExit(3500)){$proc.Kill();[void]$proc.WaitForExit(1000)}} catch {}
 $proc.Dispose()
}
