param([string]$Titolo = 'PadNook', [string]$Messaggio = '')
Add-Type -AssemblyName System.Windows.Forms
$n = New-Object System.Windows.Forms.NotifyIcon
$n.Icon = [System.Drawing.SystemIcons]::Information
$n.Visible = $true
$n.ShowBalloonTip(5000, $Titolo, $Messaggio, 'Info')
Start-Sleep -Seconds 6
$n.Dispose()
