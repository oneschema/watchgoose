#!/bin/bash
# SPDX-License-Identifier: MPL-2.0

# smf.sh WATCHGOOSE: checks `watchgoose install`, `uninstall`, `start` and `stop` with the real SMF.
#
# Run it as an ordinary user with the rights profile Service Management, on a machine where
# watchgoose isn't in use. Its state goes to a temporary directory in $HOME, which has to be on ZFS.
# The log of the service stays in /var/svc/log, because only root can delete it.
set -u
[ $# = 1 ] && [ -x "$1" ] || { echo "usage: smf.sh PATH-OF-WATCHGOOSE" >&2; exit 2; }
me=$(/usr/bin/id -u); [ "$me" != 0 ] || { echo "run this as an ordinary user" >&2; exit 2; }
original=$(realpath "$1"); export LC_ALL=C
service=site/watchgoose/daemon; fmri=svc:/$service:uid$me; other=svc:/$service:other
[ -z "$(svccfg list "$service")" ] || { echo "$service exists already, so nothing was tested" >&2; exit 2; }
work=$(mktemp -d "$HOME/watchgoose-live.XXXXXX") || exit 2
export XDG_STATE_HOME=$work/state XDG_CONFIG_HOME=$work/config TMPDIR=$work/tmp
mkdir -p "$work/bin" "$work/my 100% it's bin" "$work/path 5% dir" "$work/root" "$TMPDIR"
cp "$original" "$work/bin/watchgoose"; cp "$original" "$work/my 100% it's bin/watchgoose"
plain=$work/bin/watchgoose; odd="$work/my 100% it's bin/watchgoose"; watchgoose=$plain
export PATH="$work/path 5% dir:$PATH" WATCHGOOSE_LIVE_SECRET=from-the-installing-shell GIT_CONFIG_NOSYSTEM=1

passes=0; failures=0
pass() { echo "PASS  $1"; passes=$((passes + 1)); }
fail() { echo "FAIL  $1"; failures=$((failures + 1)); [ -z "${2:-}" ] || printf '%s\n' "$2" | sed 's/^/      /'; }
# check NAME COMMAND...: passes if the command succeeds
check() { local name=$1 out; shift; if out=$("$@" 2>&1); then pass "$name"; else fail "$name" "$out"; fi; }
# ends CODE NAME TEXT COMMAND...: the command has to end with CODE and print TEXT
ends() { local want=$1 name=$2 text=$3 out code; shift 3; out=$("$@" 2>&1); code=$?
    if [ $code = "$want" ] && [[ $out == *"$text"* ]]; then pass "$name"; else fail "$name" "exit $code, wanted $want and '$text': $out"; fi; }
succeeds() { ends 0 "$@"; }
refused() { ends 1 "$@"; }
# within SECONDS COMMAND...: tries until the command succeeds
within() { local end=$((SECONDS + $1)); shift; until "$@"; do [ $SECONDS -lt $end ] || return 1; sleep 0.2; done; }
prop() { svcprop -p "$1" "$fmri" 2>/dev/null; }
state_is() { [ "$(prop restarter/state)" = "$1" ]; }
gone() { [ -z "$(svccfg list "$service:uid$me")" ] && ! svcprop "$fmri" >/dev/null 2>&1; }
main_pid() { prop restarter/start_pid; }
daemon_pid() { "$watchgoose" watchman --no-spawn get-pid 2>/dev/null | tr -d ' \n' | sed -n 's/.*"pid":\([0-9]*\).*/\1/p'; }
answers_as_service() { local pid; pid=$(daemon_pid); [ -n "$pid" ] && [ "$pid" = "$(main_pid)" ]; }
is_another_process() { answers_as_service && [ "$(main_pid)" != "$1" ]; }
no_process() { ! pgrep -u "$me" -f "^$work/" >/dev/null; }
lines_in() { [ "$(cat "$1" 2>/dev/null | wc -l)" -ge "$2" ]; }

cleanup() {
    pfexec svcadm disable -s -t "$fmri" >/dev/null 2>&1; "$plain" stop >/dev/null 2>&1
    for i in "$fmri" "$other"; do pfexec svccfg delete "$i" >/dev/null 2>&1; done
    pfexec svccfg delete "$service" >/dev/null 2>&1
    pkill -u "$me" -f "^/bin/sh $work/" 2>/dev/null
    rm -rf "$work"
    echo "left over: '$(svccfg list '*watchgoose*')'"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

echo "--- Refused installations"
pfexec svccfg add $service; pfexec svccfg -s $service add "uid$me"
refused "install over a foreign instance" "wasn't installed by watchgoose" "$watchgoose" install --no-watchman
refused "uninstall of a foreign instance" "wasn't installed by watchgoose" "$watchgoose" uninstall --no-watchman
check "the foreign instance is still there" svcprop "$fmri"
pfexec svccfg delete "$fmri"; pfexec svccfg -s $service add other
succeeds "a daemon of its own starts" "" "$watchgoose" start
refused "install while another daemon runs" "Stop it with \`watchgoose stop\`" "$watchgoose" install --no-watchman
succeeds "the daemon of its own stops" '"was_running":true' "$watchgoose" --json stop
refused "install with a relative entry in PATH" "isn't an absolute path" env PATH="$PATH:bin" "$watchgoose" install --no-watchman
refused "install with --socket" "Leave out \`--socket\`" "$watchgoose" --socket="$work/sock" install --no-watchman
refused "install with a PATH that is too long" "more than 4095 bytes" env PATH="$PATH:/$(head -c 4100 /dev/zero | tr '\0' a)" "$watchgoose" install --no-watchman
check "no instance was left" gone

echo "--- Installation"
succeeds "install" "{\"file\":\"$fmri\",\"status\":\"installed\"}" "$watchgoose" --json install --no-watchman
check "the daemon that answers is the service" answers_as_service
check "it runs as this user, not as root" test "$(ps -o uid= -o ruid= -p "$(main_pid)" | tr -s ' ')" = " $me $me"
check "with this user's groups" test "$(pcred "$(main_pid)" | grep -c 'gid=0')" = 0
environment=$(pargs -e "$(main_pid)")
for wanted in "PATH=$PATH" "HOME=$HOME" "XDG_STATE_HOME=$XDG_STATE_HOME" "GIT_CONFIG_NOSYSTEM=1"; do
    check "its environment has ${wanted%%=*}" grep -qF ": $wanted" <<< "$environment"
done
check "but nothing else of this shell" test "$(grep -c WATCHGOOSE_LIVE_SECRET <<< "$environment")" = 0
echo "      shown to people:"; "$watchgoose" install --no-watchman 2>&1 | sed 's/^/      /'
succeeds "install twice" '"status":"already_installed"' "$watchgoose" --json install --no-watchman
refused "install with another PATH" "has other settings" env PATH="$PATH:/another" "$watchgoose" install --no-watchman
log=$(svcs -L "$fmri")
check "the log has something" grep -q "listener" "$log"
succeeds "the advice names the log" "run \`tail $log\`" "$watchgoose" install --no-watchman

echo "--- Crashes"
"$watchgoose" watch "$work/root" >/dev/null
printf '#!/bin/sh\necho $$ >> "%s/crashed"\nulimit -c unlimited\nkill -SEGV $$\n' "$work" > "$work/crash.sh"
printf '#!/bin/sh\necho $$ >> "%s/slept"\nsleep 300\n' "$work" > "$work/sleep.sh"; chmod +x "$work"/*.sh
crash_trigger() { "$watchgoose" watchman -- trigger "$work/root" crash '*.crash' -- "$work/crash.sh" >/dev/null; }
crash_trigger; before=$(main_pid)
for i in 1 2 3; do touch "$work/root/$i.crash"; within 20 lines_in "$work/crashed" $i; done
sleep 3
check "three commands of a trigger crashed" lines_in "$work/crashed" 3
check "at least one dumped core" test -n "$(find "$work" -name 'core*' -type f)"
check "the daemon is still the same" test "$(main_pid)" = "$before"
check "and answers" answers_as_service
"$watchgoose" watchman -- trigger "$work/root" sleep '*.sleep' -- "$work/sleep.sh" >/dev/null
touch "$work/root/a.sleep"; within 20 lines_in "$work/slept" 1; sleeper=$(tail -1 "$work/slept")
kill -ABRT "$before"
check "a crashed daemon is started again" within 20 is_another_process "$before"
echo "      a trigger's command that ran during the crash: $(kill -0 "$sleeper" 2>/dev/null && echo "still runs" || echo "has ended")"
before=$(main_pid); kill -KILL "$before"
check "a killed daemon is started again" within 20 is_another_process "$before"
check "it still has its watch" bash -c '"$1" --json list | grep -qF "$2/root"' - "$watchgoose" "$work"
before=$(main_pid); "$watchgoose" watchman shutdown-server >/dev/null 2>&1; sleep 4
echo "      after \`watchman shutdown-server\`: $(is_another_process "$before" && echo "SMF started it again" || echo "it stays stopped")"

# A trigger's command has a process group of its own, so the crashes above don't prove this.
fatal=$(ctstat -v -i "$(prop restarter/contract)" | grep "fatal event set")
check "SMF ends nothing after a crash in the contract" test "$(tr -s ' \t' ' ' <<< "$fatal")" = " fatal event set: hwerr"

echo "--- Stop and start"
succeeds "stop" '"was_running":true' "$watchgoose" --json stop
check "the service is disabled" state_is disabled
check "but only until the next boot" test "$(svcprop -c -p general/enabled "$fmri") $(prop general_ovr/enabled)" = "true false"
check "nothing of it runs" within 5 no_process
sleep 6
check "it stays stopped" state_is disabled
succeeds "stop twice" '"was_running":false' "$watchgoose" --json stop
succeeds "watchgoose start starts the service" '"is_new":true' "$watchgoose" --json start
check "it is what answers" answers_as_service
"$watchgoose" stop >/dev/null
succeeds "install starts a stopped service" '"status":"already_installed"' "$watchgoose" --json install --no-watchman
check "it is what answers" answers_as_service
pfexec svcadm mark maintenance "$fmri"; within 10 state_is maintenance
succeeds "watchgoose start gets it out of maintenance" '"is_new":true' "$watchgoose" --json start
check "it is what answers" answers_as_service
pfexec svcadm mark maintenance "$fmri"; within 10 state_is maintenance
succeeds "stop in maintenance" "" "$watchgoose" --json stop
check "the service is disabled" state_is disabled
"$watchgoose" start >/dev/null; before=$(main_pid)
succeeds "watchgoose start with a socket" '"is_new":true' "$watchgoose" --json --socket "$work/own.sock" start
succeeds "its daemon stops" '"was_running":true' "$watchgoose" --json --socket "$work/own.sock" stop
check "the service is still the same" test "$(main_pid)" = "$before"
check "and still answers" answers_as_service
other_home() { env XDG_STATE_HOME="$work/state2" "$watchgoose" --json "$@"; }
succeeds "stop with another XDG_STATE_HOME" '"was_running":false' other_home stop
succeeds "start with another XDG_STATE_HOME" "$work/state2" other_home start
succeeds "stop of that daemon" '"was_running":true' other_home stop
check "the service is still the same" test "$(main_pid)" = "$before"
check "and still answers" answers_as_service

echo "--- Uninstallation"
succeeds "uninstall" '"status":"removed"' "$watchgoose" --json uninstall --no-watchman
check "the instance is gone" gone
check "no process" within 10 no_process
check "another user's instance is still there" test -n "$(svccfg list "$service")"
check "the saved watches are still there" test -n "$(find "$XDG_STATE_HOME" -name state -size +0)"
succeeds "uninstall twice" '"status":"absent"' "$watchgoose" --json uninstall --no-watchman
succeeds "watchgoose start without a service" '"is_new":true' "$watchgoose" --json start
check "no service was started" gone
"$watchgoose" stop >/dev/null 2>&1

echo "--- A daemon that crashes at startup"
lock=$("$watchgoose" socket).lock; rm -f "$lock"; mkdir "$lock"; started=$SECONDS
out=$("$watchgoose" install --no-watchman 2>&1); code=$?
check "install with a daemon that crashes fails" test $code = 1
check "it says so" grep -q "its daemon has ended" <<< "$out"
check "it fails in under 5 seconds" test $((SECONDS - started)) -lt 5
printf '%s\n' "$out" | sed 's/^/      /'
advice=$(sed -n 's/.*To see its log, run `\(.*\)`.*/\1/p' <<< "$out")
check "the instance is gone" gone
check "but the advised command still shows the log" bash -c '[ -n "$1" ] && timeout 5 $1 </dev/null | grep -q .' - "$advice"
rmdir "$lock"

echo "--- A path with spaces, a quote and a percent sign"
watchgoose=$odd
succeeds "install" '"status":"installed"' "$watchgoose" --json install --no-watchman
check "the daemon that answers is the service" answers_as_service
check "it runs that program" test "$(ls -l "/proc/$(main_pid)/path/a.out" | sed 's/.* -> //')" = "$odd"
succeeds "install twice" '"status":"already_installed"' "$watchgoose" --json install --no-watchman
succeeds "uninstall" '"status":"removed"' "$watchgoose" --json uninstall --no-watchman
check "the instance is gone" gone
check "no process" within 10 no_process

echo; echo "$passes passed, $failures failed"; [ "$failures" = 0 ]
