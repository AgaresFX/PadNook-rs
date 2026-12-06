[Console]::OutputEncoding = [Text.Encoding]::UTF8
$u = (Get-Date) - (Get-CimInstance Win32_OperatingSystem).LastBootUpTime
'{0}g {1}h {2}m' -f $u.Days, $u.Hours, $u.Minutes
