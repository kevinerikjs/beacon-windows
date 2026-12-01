# Beacon test VM first-logon setup (BEAM-75): VMware Tools, OpenSSH server with the lab key, no sleep.
$ErrorActionPreference = "Continue"
Start-Transcript -Path C:\beam-setup.log -Append
$cfg = Split-Path -Parent $MyInvocation.MyCommand.Path
# The Windows install disc also has setup.exe at its root: pick the tools disc by its label.
$tools = Get-Volume | Where-Object { $_.FileSystemLabel -eq "VMware Tools" -and $_.DriveLetter } | Select-Object -First 1
if ($tools) { Start-Process -Wait "$($tools.DriveLetter):\setup.exe" -ArgumentList '/S /v "/qn REBOOT=R"' }
Start-Process -Wait msiexec.exe -ArgumentList "/i `"$cfg\OpenSSH-ARM64.msi`" /qn"
Set-Service sshd -StartupType Automatic
Start-Service sshd
New-NetFirewallRule -Name sshd-beam -DisplayName "OpenSSH (Beacon test VM)" -Protocol TCP -LocalPort 22 -Action Allow -Profile Any -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force C:\ProgramData\ssh | Out-Null
Copy-Item "$cfg\authorized_keys" C:\ProgramData\ssh\administrators_authorized_keys -Force
icacls C:\ProgramData\ssh\administrators_authorized_keys /inheritance:r /grant "Administrators:F" /grant "SYSTEM:F"
New-ItemProperty -Path HKLM:\SOFTWARE\OpenSSH -Name DefaultShell -Value "C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe" -PropertyType String -Force
Get-NetConnectionProfile | Set-NetConnectionProfile -NetworkCategory Private
powercfg /change standby-timeout-ac 0
powercfg /change monitor-timeout-ac 0
powercfg /hibernate off
"done $(Get-Date -Format o)" | Out-File C:\beam-setup-done.txt
Stop-Transcript
Restart-Computer -Force
