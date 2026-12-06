[Console]::OutputEncoding = [Text.Encoding]::UTF8
$d = Get-PSDrive -Name C
$free = [math]::Round($d.Free / 1GB)
$total = [math]::Round(($d.Used + $d.Free) / 1GB)
@{ text = "$free GB"; value = $free; sub = "liberi su $total GB" } | ConvertTo-Json -Compress
