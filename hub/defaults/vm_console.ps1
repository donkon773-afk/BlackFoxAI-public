# Persistent console of one running VirtualBox machine (COM). Started by hub_vmconsole.py.
# One JSON command per stdin line, one JSON reply per stdout line. ASCII only: PowerShell 5.1 reads this file as ANSI.
param([Parameter(Mandatory = $true)][ValidatePattern('^[0-9a-fA-F-]{36}$')][string]$Uuid)
$ErrorActionPreference = "Stop"
$out = [Console]::Out
function Send($value) { $out.WriteLine(($value | ConvertTo-Json -Compress)); $out.Flush() }

$session = $null
try {
    $vbox = New-Object -ComObject VirtualBox.VirtualBox
    $session = New-Object -ComObject VirtualBox.Session
    $vbox.FindMachine($Uuid).LockMachine($session, 1)    # 1 = shared lock: the machine keeps running as it is
    $console = $session.Console
    $display = $console.Display
    $mouse = $console.Mouse
    $keyboard = $console.Keyboard
    Send @{ ok = $true; ready = $true }
    while ($null -ne ($line = [Console]::In.ReadLine())) {
        try {
            $cmd = $line | ConvertFrom-Json
            switch ($cmd.c) {
                "frame" {
                    $bytes = $display.TakeScreenShotToArray(0, [int]$cmd.w, [int]$cmd.h, 0x20474E50)   # PNG
                    Send @{ ok = $true; png = [Convert]::ToBase64String([byte[]]$bytes) }
                }
                "caps" { Send @{ ok = $true; absolute = [bool]$mouse.AbsoluteSupported; relative = [bool]$mouse.RelativeSupported } }
                "mouse" {
                    # each event: [a, b, wheel, buttons]; absolute: a,b = screen pixels from 1; relative: a,b = movement
                    foreach ($e in $cmd.events) {
                        if ($cmd.absolute) { $mouse.PutMouseEventAbsolute([int]$e[0], [int]$e[1], [int]$e[2], 0, [int]$e[3]) }
                        else { $mouse.PutMouseEvent([int]$e[0], [int]$e[1], [int]$e[2], 0, [int]$e[3]) }
                    }
                    Send @{ ok = $true }
                }
                "scan" {
                    foreach ($code in $cmd.codes) { [void]$keyboard.PutScancode([int]$code) }
                    Send @{ ok = $true }
                }
                "quit" { break }
                default { Send @{ ok = $false; error = "unknown command" } }
            }
            if ($cmd.c -eq "quit") { break }
        } catch {
            Send @{ ok = $false; error = "command failed" }
        }
    }
} catch {
    Send @{ ok = $false; error = "cannot attach to the machine" }
} finally {
    if ($session) { try { $session.UnlockMachine() } catch { } }
}
