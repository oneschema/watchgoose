# SPDX-License-Identifier: MPL-2.0

# windows.ps1 -Watchgoose PATH -Work DIRECTORY: checks `watchgoose install` and `uninstall` with the
# real Task Scheduler.
#
# Run it with PowerShell 7 as a user who is logged in, in a shell that isn't elevated, on a machine
# where watchgoose isn't in use. Task Scheduler and %LOCALAPPDATA%\watchgoose are the real ones.
param([Parameter(Mandatory)][string]$Watchgoose, [Parameter(Mandatory)][string]$Work)
$me=[Security.Principal.WindowsIdentity]::GetCurrent()
if (([Security.Principal.WindowsPrincipal]$me).IsInRole('Administrators')) { 'run this in a shell that is not elevated'; exit 2 }
$state="$env:LOCALAPPDATA\watchgoose"; $file="$state\service.json"; $superlock="$state\service.lock"; $task="watchgoose-$($me.User.Value)"
if ((Test-Path $state) -or $(schtasks /query /tn $task *> $null; $LASTEXITCODE -eq 0)) { "$state or $task exists already, so nothing was tested"; exit 2 }
if (Test-Path $Work) { "$Work exists already"; exit 2 }
$plain="$Work\bin\watchgoose.exe"; $odd="$Work\R&D 100% bin\watchgoose.exe"; $root="$Work\root"
foreach ($program in $plain,$odd) { New-Item -ItemType Directory -Force ([IO.Path]::GetDirectoryName($program)) | Out-Null; [IO.File]::Copy($Watchgoose,$program) }
New-Item -ItemType Directory $root | Out-Null
$path=(($env:PATH -split ';') | Where-Object { $_ -and [IO.Path]::IsPathFullyQualified($_) }) -join ';'
$env:PATH="$Work\bin;$path"; $path=$env:PATH; $env:WATCHGOOSE_LIVE_SECRET='from the installing shell'; $w=$plain
$script:passes=0; $script:failures=0
function Check($name,$ok,$why='') { if ($ok) { "PASS  $name"; $script:passes++ } else { "FAIL  $name"; "      $why"; $script:failures++ } }
function Run { $out=(& $w @args 2>&1 | Out-String).Trim(); [pscustomobject]@{ Code=$LASTEXITCODE; Out=$out } }
function Expect($name,$code,$text) { $r=Run @args; Check $name ($r.Code -eq $code -and $r.Out.Contains($text)) "exit $($r.Code), wanted $code and '$text': $($r.Out)" }
function Within($seconds,[scriptblock]$what) { $end=(Get-Date).AddSeconds($seconds); while (-not (& $what)) { if ((Get-Date) -gt $end) { return $false }; Start-Sleep -Milliseconds 200 }; $true }
function DaemonPid { $r=Run watchman get-pid; if ($r.Code -eq 0 -and $r.Out -match '"pid":\s*(\d+)') { [int]$Matches[1] } }
function SupervisorPid { if (Test-Path $superlock) { [int](Get-Content -Raw $superlock) } }
function Has($id) { $null -ne $id -and $null -ne (Get-Process -Id $id -ErrorAction SilentlyContinue) }
function HasTask { schtasks /query /tn $task *> $null; $LASTEXITCODE -eq 0 }
function Ours { @(Get-Process watchgoose -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$Work\*" }) }
function IsService { $id=DaemonPid; $id -and (Get-Process -Id $id).Parent.Id -eq (SupervisorPid) }
function NothingLeft($when) {
  Check "${when}: no task" (-not (HasTask)); Check "${when}: no files of the service" (-not (Test-Path "$state\service.*"))
  Check "${when}: no process" (Within 5 { (Ours).Count -eq 0 }) ((Ours | Out-String)) }
try {
'--- Refused installations'
Expect 'install with --socket' 1 'Leave out `--socket`' --socket=\\.\pipe\watchgoose-live install --no-watchman
$env:PATH="$path;tools"; Expect 'install with a relative entry in PATH' 1 "isn't an absolute path" install --no-watchman; $env:PATH=$path
Expect 'a daemon of its own starts' 0 '' start
Expect 'install while another daemon runs' 1 'Stop it with `watchgoose stop`' install --no-watchman
Expect 'the daemon of its own stops' 0 '' stop
Check 'nothing was left' (-not (HasTask) -and -not (Test-Path $file))
Set-Content $file '{"mine":true}'
Expect 'install over a foreign file' 1 "wasn't written by watchgoose" install --no-watchman
Expect 'uninstall of a foreign file' 1 "wasn't written by watchgoose" uninstall --no-watchman
Check 'the foreign file is unchanged' ((Get-Content $file) -eq '{"mine":true}'); Remove-Item $file
schtasks /create /tn $task /sc once /st 00:00 /tr 'cmd /c exit' *> $null
Expect 'install over a foreign task' 1 "wasn't created by watchgoose" install --no-watchman
Expect 'uninstall of a foreign task' 1 "wasn't created by watchgoose" uninstall --no-watchman
Check 'the foreign task is still there' (HasTask); schtasks /delete /tn $task /f *> $null
'--- Installation'
$sw=[Diagnostics.Stopwatch]::StartNew()
Expect 'install' 0 '"status":"installed"' --json install --no-watchman; "      it took $($sw.ElapsedMilliseconds) ms"
Check 'the task is there' (HasTask); Check 'the daemon that answers is the service' (IsService)
$d=DaemonPid; $p=Get-Process -Id $d; "      session $($p.SessionId), priority $($p.PriorityClass)"
Check 'its priority is normal' ($p.PriorityClass -eq 'Normal')
Expect 'a second identical install' 0 '"status":"already_installed"' --json install --no-watchman
Check "the daemon wasn't restarted" ((DaemonPid) -eq $d)
Check 'there is one supervisor' (Within 6 { (Ours).Count -eq 2 }) "$((Ours).Id)"
$env:PATH="$path;C:\another"; Expect 'install with another PATH' 1 'watchgoose uninstall' install --no-watchman; $env:PATH=$path
$env:PATH="$path;;"; Expect 'install with only another empty entry in PATH' 0 '"status":"already_installed"' --json install --no-watchman; $env:PATH=$path
'--- Environment'
Set-Content "$Work\env.cmd" "@set > `"$Work\env.new`"`r`n@move /y `"$Work\env.new`" `"$Work\env.txt`" > nul"
Expect 'watch' 0 '' watch $root
$out=(& $w watchman '--' trigger $root env '*.txt' '--' "$Work\env.cmd" 2>&1 | Out-String).Trim(); Check 'trigger' ($LASTEXITCODE -eq 0) $out; "      $($out -replace '\s+',' ')"
Set-Content "$root\a.txt" 1; Check 'the trigger runs' (Within 20 { Test-Path "$Work\env.txt" }) "$(Get-Content "$state\log" -Tail 8 | Out-String) $((Run root-status $root).Out) $(Get-ChildItem $Work | Out-String)"
$vars=Get-Content "$Work\env.txt" -ErrorAction SilentlyContinue
Check 'the trigger has the PATH of the shell' (@($vars | Where-Object { $_ -ieq "PATH=$path" }).Count -eq 1) "$($vars | Where-Object { $_ -like 'path=*' })"
Check "the trigger doesn't have other variables of the shell" (-not ($vars -match 'WATCHGOOSE_LIVE_SECRET'))
Check 'the trigger has the variables of a login' (@($vars -match '^(APPDATA|USERPROFILE|LOCALAPPDATA)=').Count -eq 3)
'--- Life'
$d=DaemonPid; Stop-Process -Id $d -Force; $sw.Restart()
Check 'a killed daemon comes back' (Within 30 { $n=DaemonPid; $n -and $n -ne $d }); "      it took $($sw.ElapsedMilliseconds) ms"
Expect 'it still has its watch' 0 'root' --json list
Check 'the log says why' ((Get-Content -Raw "$state\log") -match 'the daemon has ended .*started again in 5 seconds') (Get-Content -Raw "$state\log")
Expect 'watchgoose stop' 0 '"was_running":true' --json stop
Check 'the supervisor ends' (Within 5 { (Ours).Count -eq 0 }); Start-Sleep 8
Check 'it stays stopped' ($null -eq (DaemonPid) -and (Ours).Count -eq 0)
Expect 'watchgoose start starts the service' 0 '"is_new":true' --json start; Check 'and it is what answers' (IsService)
Expect 'watchgoose start again' 0 '"is_new":false' --json start
$bad5=0; foreach ($i in 1..5) { $a=Run --json stop; $b=Run --json start; if ($a.Code -or $b.Code -or -not (IsService)) { $bad5++; "      $($a.Out) $($b.Out)" } }
Check 'five times stop and start at once' ($bad5 -eq 0)
[void](Run stop); [void](Within 5 { (Ours).Count -eq 0 })
Expect 'install starts a stopped service' 0 '"status":"already_installed"' --json install --no-watchman; Check 'and it answers' (IsService)
schtasks /end /tn $task *> $null; Start-Sleep 1
Check 'the daemon survives the end of the task' (IsService)
Expect 'stop after the end of the task' 0 '"was_running":true' --json stop; Expect 'start after it' 0 '"is_new":true' --json start
$s=SupervisorPid; Stop-Process -Id $s -Force; Start-Sleep 1
Check 'the daemon survives its supervisor' ($null -ne (DaemonPid))
Expect 'stop without a supervisor' 0 '"was_running":true' --json stop; Expect 'start after it' 0 '"is_new":true' --json start; Check 'with a supervisor again' (IsService)
Stop-Process -Id (DaemonPid) -Force; Expect 'stop right after the daemon was killed' 0 '"was_running":true' --json stop; Start-Sleep 8
Check 'nothing runs 8 seconds later' ((Ours).Count -eq 0) "$((Ours).Id)"; Check 'no request to stop is left' (-not (Test-Path "$state\service.stop")); Expect 'stop again' 0 '"was_running":false' --json stop
Move-Item $plain "$plain.moved.exe"; $w="$plain.moved.exe"; Expect 'start after the program was moved' 1 "doesn't exist any more" start; $w=$plain; Move-Item "$plain.moved.exe" $plain
schtasks /delete /tn $task /f *> $null; [void](Run stop)
Expect 'start without the task' 1 'watchgoose install' start
Expect 'install creates the task again' 0 '"status":"already_installed"' --json install --no-watchman; Check 'the task is back' (HasTask)
'--- Uninstallation'
Expect 'uninstall' 0 '"status":"removed"' --json uninstall --no-watchman; NothingLeft 'after uninstall'
Check 'the saved watches are still there' ((Get-Item "$state\state").Length -gt 0)
Expect 'uninstall twice' 0 '"status":"absent"' --json uninstall --no-watchman
Expect 'watchgoose start without a service' 0 '"is_new":true' --json start; Check 'no service was started' ($null -eq (SupervisorPid)); [void](Run stop)
Expect 'install' 0 '"status":"installed"' --json install --no-watchman; Stop-Process -Id (DaemonPid) -Force; Start-Sleep -Milliseconds 500; $sw.Restart()
Expect 'uninstall while the restart is pending' 0 '"status":"removed"' --json uninstall --no-watchman; "      it took $($sw.ElapsedMilliseconds) ms"; NothingLeft 'after it'
'--- A daemon that fails at startup'
$sw.Restart(); (Get-Item "$state\log").IsReadOnly=$true
Expect 'install with a log that cannot be written' 1 "The service isn't installed" install --no-watchman; "      it took $($sw.ElapsedMilliseconds) ms"
(Get-Item "$state\log").IsReadOnly=$false; NothingLeft 'after the failure'
Set-Content "$Work\c.toml" ''; Expect 'install with a config file' 0 '"status":"installed"' --json --config-file "$Work\c.toml" install --no-watchman
[void](Run stop); Set-Content "$Work\c.toml" 'this is broken ['; Expect 'start with a broken config file' 1 "didn't respond within 20 seconds" start
Check 'the log has the reason' ((Get-Content "$state\log" -Tail 12 | Out-String) -match 'c\.toml') (Get-Content "$state\log" -Tail 12 | Out-String)
Set-Content "$Work\c.toml" ''; Check 'it starts once the file is repaired' (Within 10 { IsService })
[void](Run stop); Set-Content "$Work\c.toml" 'this is broken ['; Expect 'start with a broken config file again' 1 "didn't respond within 20 seconds" start
Expect 'stop a service whose daemon keeps failing' 0 '"was_running":true' --json stop; Set-Content "$Work\c.toml" ''; Start-Sleep 8
Check 'nothing runs 8 seconds later' ((Ours).Count -eq 0) "$((Ours).Id)"; Expect 'uninstall a stopped service' 0 '"status":"removed"' --json uninstall --no-watchman; NothingLeft 'after that'
'--- An odd path'
$w=$odd; Expect 'install' 0 '"status":"installed"' --json install --no-watchman; Check 'the daemon that answers is the service' (IsService)
Check 'it runs that program' ((Get-Process -Id (DaemonPid)).Path -eq $odd)
Expect 'human-readable install' 0 'Its log is' install --no-watchman; "$((Run install --no-watchman).Out)" -replace '(?m)^','      '
Expect 'uninstall' 0 'Stopped and removed the service' uninstall --no-watchman; NothingLeft 'after the last uninstall'
'--- watchman.exe'
$w=$plain; $link="$Work\bin\watchman.exe"; $hash=(Get-FileHash $plain).Hash
$record="$Work\bin\watchman.watchgoose.json"
function StarterIsOurs { (Test-Path $link) -and (Test-Path $record) -and ((Get-Content $record | ConvertFrom-Json).watchgoose -eq $plain) }
function Version($name) { $out=(& watchman version 2>&1 | Out-String).Trim(); Check $name ($LASTEXITCODE -eq 0 -and $out -match '"version":\s*"') "exit ${LASTEXITCODE}: $out"; "      $($out -replace '\s+',' ')" }
function Show { $r=Run @args; "      `$ watchgoose $args"; $r.Out -replace '(?m)^','      '; "      exit $($r.Code)" }
icacls "$Work\bin" /deny "*$($me.User.Value):(WD)" *> $null
$r=Run --json install; Check 'install fails where nothing can be created' ($r.Code -eq 1 -and $r.Out.Contains('"reason":"cannot_create","status":"failed"')) "exit $($r.Code): $($r.Out)"; Show install
Check 'there is no watchman.exe' (-not (Test-Path $link)); Check 'the service is installed anyway' ((HasTask) -and (IsService))
icacls "$Work\bin" /remove:d "*$($me.User.Value)" *> $null
$d=DaemonPid; Expect 'install --no-service creates watchman.exe' 0 '"reason":null,"status":"installed"' --json install --no-service
Check 'it is for watchgoose.exe' (StarterIsOurs); Check "the daemon wasn't restarted" ((DaemonPid) -eq $d)
Expect 'uninstall deletes both' 0 '"reason":null,"status":"removed"' --json uninstall; NothingLeft 'after it'
$r=Run install; Check 'install creates watchman.exe' ($r.Code -eq 0 -and $r.Out.Contains('Created') -and $r.Out.Contains('watchman.exe') -and (StarterIsOurs)) "exit $($r.Code): $($r.Out)"; $r.Out -replace '(?m)^','      '
$found=(Get-Command watchman -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source; Check 'PATH finds it' ($found -eq $link) "$found"
Version '`watchman version` gets a response'
Expect 'a second install says that it is there already' 0 'There is already' install
Expect 'also as JSON' 0 '"reason":null,"status":"already_installed"' --json install
[void](Run stop); [void](Within 5 { (Ours).Count -eq 0 })
Move-Item $plain "$plain.old.exe"; [IO.File]::Copy($Watchgoose,$plain); [IO.File]::AppendAllText($plain,'another build')
[void](Run start); Version '`watchman version` gets a response after watchgoose.exe was replaced'
Expect 'watchman.exe is still ours' 0 '"reason":null,"status":"already_installed"' --json install
$w="$Work\bin\WATCHGOOSE.EXE"; Expect 'uninstall deletes watchman.exe, also with another case' 0 '"reason":null,"status":"removed"' --json uninstall --no-service; $w=$plain
Check 'only watchman.exe is gone' (-not (Test-Path $link) -and -not (Test-Path $record) -and (Get-FileHash $plain).Hash -ne $hash)
Expect 'uninstall twice' 0 '"reason":null,"status":"absent"' --json uninstall; NothingLeft 'after that uninstall'
[IO.File]::Copy($plain,$link); $copy=(Get-FileHash $link).Hash
Expect 'install is refused beside another file' 1 '"reason":"not_ours","status":"failed"' --json install; NothingLeft 'after that refusal'
Expect 'with --no-service, that is a failure' 1 'exists already' install --no-service
Expect 'uninstall leaves another file, even a copy of watchgoose.exe' 0 '"reason":"not_ours","status":"skipped"' --json uninstall
Check 'that file is unchanged' ((Get-FileHash $link).Hash -eq $copy)
} catch { "FAIL  the script itself: $_ $($_.ScriptStackTrace)"; $script:failures++ } finally {
  $w=$plain; if (Test-Path $file) { [void](Run uninstall --no-watchman) }; [void](Run stop)
  if (HasTask) { schtasks /delete /tn $task /f *> $null }
  Ours | Stop-Process -Force; Start-Sleep 1
  Remove-Item $Work,$state -Recurse -Force
  Check 'nothing is left' (-not (Test-Path $state) -and -not (Test-Path $Work) -and -not (HasTask) -and (Ours).Count -eq 0)
}
''; "$($script:passes) passed, $($script:failures) failed"
