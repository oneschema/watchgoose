#!/bin/bash
# SPDX-License-Identifier: MPL-2.0

# <llm-prose>
# launchd.sh WATCHY: checks `watchy install` and `uninstall` with the real launchd.
#
# Run it as an ordinary user who is logged in on the screen, on a machine where watchy isn't in use.
# Its state goes to a temporary directory beside this script. The plist has to go to the real
# directory, ~/Library/LaunchAgents.
# </llm-prose>
set -u
[ $# = 1 ] && [ -x "$1" ] || { echo "usage: launchd.sh PATH-OF-WATCHY" >&2; exit 2; }
[ "$(id -u)" != 0 ] || { echo "run this as an ordinary user" >&2; exit 2; }
original=$(realpath "$1"); here=$(cd "$(dirname "$0")" && pwd -P)
label=dev.watchy.daemon; target=gui/$(id -u)/$label
agents=$HOME/Library/LaunchAgents; plist=$agents/$label.plist
launchctl print "$target" >/dev/null 2>&1; code=$?
if [ $code != 113 ] || [ -e "$plist" ] || [ -L "$plist" ]; then
    echo "the service exists already, or nobody is logged in (print: $code), so nothing was tested" >&2; exit 2
fi
had_agents=; [ ! -d "$agents" ] || had_agents=1
work=$(mktemp -d "$here/live.XXXXXX") || exit 2
export XDG_STATE_HOME=$work/state XDG_CONFIG_HOME=$work/config
odd_dir="$work/my 100% & <bin>"
mkdir -p "$work/bin" "$odd_dir" "$work/path 5% & dir" "$work/root"
cp "$original" "$work/bin/watchy"; cp "$original" "$odd_dir/watchy"
plain=$work/bin/watchy; odd=$odd_dir/watchy; watchy=$plain
export PATH="$work/path 5% & dir:$PATH"
export WATCHY_LIVE_SECRET=from-the-installing-shell
log=$(dirname "$("$watchy" socket)")/log

passes=0; failures=0
pass() { echo "PASS  $1"; passes=$((passes + 1)); }
fail() { echo "FAIL  $1"; failures=$((failures + 1)); [ -z "${2:-}" ] || printf '%s\n' "$2" | sed 's/^/      /'; }
# check NAME COMMAND...: passes if the command succeeds
check() { local name=$1 out; shift; if out=$("$@" 2>&1); then pass "$name"; else fail "$name" "$out"; fi; }
# succeeds NAME TEXT COMMAND...: the command has to end with 0 and print TEXT
succeeds() { local name=$1 text=$2 out code; shift 2; out=$("$@" 2>&1); code=$?
    if [ $code = 0 ] && [[ $out == *"$text"* ]]; then pass "$name"; else fail "$name" "exit $code, wanted 0 and '$text': $out"; fi; }
# refused NAME TEXT COMMAND...: the command has to end with 1 and print TEXT
refused() { local name=$1 text=$2 out code; shift 2; out=$("$@" 2>&1); code=$?
    if [ $code = 1 ] && [[ $out == *"$text"* ]]; then pass "$name"; else fail "$name" "exit $code, wanted 1 and '$text': $out"; fi; }
# within SECONDS COMMAND...: tries until the command succeeds
within() { local end=$((SECONDS + $1)); shift; until "$@"; do [ $SECONDS -lt $end ] || return 1; sleep 0.2; done; }
absent() { [ ! -e "$1" ] && [ ! -L "$1" ]; }
present() { [ -s "$1" ]; }
printed() { launchctl print "$target" 2>/dev/null | sed -n "s/^	$1 = //p"; }
state_is() { [ "$(printed state)" = "$1" ]; }
not_loaded() { launchctl print "$target" >/dev/null 2>&1; [ $? = 113 ]; }
main_pid() { printed pid; }
daemon_pid() { "$watchy" watchman --no-spawn get-pid 2>/dev/null | tr -d ' \n' | sed -n 's/.*"pid":\([0-9]*\).*/\1/p'; }
answers_as_service() { local pid; pid=$(daemon_pid); [ -n "$pid" ] && [ "$pid" = "$(main_pid)" ]; }
is_another_process() { answers_as_service && [ "$(main_pid)" != "$1" ]; }
no_process() { ! ps -axo command | grep -F "$work" | grep -qF "/watchy "; }

cleanup() {
    [ ! -e "$plist" ] || "$plain" uninstall --no-watchman >/dev/null 2>&1
    "$plain" stop >/dev/null 2>&1
    launchctl print "$target" >/dev/null 2>&1 && launchctl bootout "$target" 2>/dev/null
    [ -e "$plist" ] && grep -qF "$work" "$plist" && rm -f "$plist"
    [ -n "$had_agents" ] || rmdir "$agents" 2>/dev/null
    within 60 no_process; rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

echo "--- Refused installations"
mkdir -p "$agents"
printf '<plist/>\n' > "$plist"; cp "$plist" "$work/foreign"
refused "install over a foreign file" "wasn't installed by watchy" "$watchy" install --no-watchman
refused "uninstall of a foreign file" "wasn't installed by watchy" "$watchy" uninstall --no-watchman
check "the foreign file is unchanged" cmp "$plist" "$work/foreign"
rm -f "$plist"
cat > "$work/other.plist" <<X
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>Label</key><string>$label</string>
<key>ProgramArguments</key><array><string>/bin/sleep</string><string>1000</string></array></dict></plist>
X
launchctl bootstrap "${target%/*}" "$work/other.plist"
refused "install over a foreign loaded service" "launchd uses $work/other.plist" "$watchy" install --no-watchman
check "that service is still there" test "$(printed path)" = "$work/other.plist"
launchctl bootout "$target"; within 10 not_loaded

succeeds "a daemon of its own starts" "" "$watchy" start
refused "install while another daemon runs" "Stop it with \`watchy stop\`" "$watchy" install --no-watchman
check "no file was left" absent "$plist"
succeeds "the daemon of its own stops" "" "$watchy" stop
refused "install with a relative entry in PATH" "isn't an absolute path" env PATH="$PATH:bin" "$watchy" install --no-watchman
refused "install with an empty entry in PATH" "empty entry" env PATH="$PATH:" "$watchy" install --no-watchman
refused "install with --socket" "Leave out \`--socket\`" "$watchy" --socket="$work/sock" install --no-watchman
launchctl disable "$target"
refused "install of a disabled service" "launchctl enable $target" "$watchy" install --no-watchman
launchctl enable "$target"
check "still no file" absent "$plist"

echo "--- Installation"
succeeds "install" '"status":"installed"' "$watchy" --json install --no-watchman
check "the service runs" state_is running
check "the daemon that answers is the service" answers_as_service
succeeds "status" "" "$watchy" daemon-status
check "the plist is valid" plutil -lint "$plist"
check "the log has text" present "$log"
grep "files open" "$log" | tail -1 | sed "s/^/      /"
pid=$(main_pid)
succeeds "a second identical install" '"status":"already_installed"' "$watchy" --json install --no-watchman
check "the daemon wasn't restarted" test "$(main_pid)" = "$pid"
refused "install with another PATH" "watchy uninstall" env PATH="$PATH:/another" "$watchy" install --no-watchman
"$watchy" install --no-watchman | sed "s/^/      /"

echo "--- Environment"
cat > "$work/print-env" <<EOF2
#!/bin/sh
env > '$work/env.new' && mv '$work/env.new' '$work/env'
EOF2
chmod +x "$work/print-env"
succeeds "watch" "" "$watchy" watch "$work/root"
succeeds "trigger" "" "$watchy" watchman -- trigger "$work/root" env '*.txt' -- "$work/print-env"
echo 1 > "$work/root/a.txt"
check "the trigger runs" within 20 present "$work/env"
check "the trigger has the PATH of the shell" grep -qxF "PATH=$PATH" "$work/env"
check "the trigger doesn't have other variables of the shell" bash -c '! grep -q WATCHY_LIVE_SECRET "$1"' - "$work/env"
echo "      its variables: $(cut -d= -f1 "$work/env" | sort | tr '\n' ' ')"

echo "--- Life"
pid=$(main_pid); kill -KILL "$pid"
check "a killed daemon comes back" within 30 is_another_process "$pid"
succeeds "it still has its watch" "$work/root" "$watchy" --json list
pid=$(main_pid); kill -KILL "$pid"; started=$SECONDS
succeeds "watchy start while launchd waits to restart it" '"is_new":true' "$watchy" --json start
check "a new process answers (after $((SECONDS - started)) seconds)" is_another_process "$pid"
succeeds "watchy stop" '"was_running":true' "$watchy" --json stop
check "the service is stopped" within 10 state_is "not running"
sleep 13
check "it stays stopped" state_is "not running"
succeeds "install starts a stopped service" '"status":"already_installed"' "$watchy" --json install --no-watchman
check "and it answers" answers_as_service
"$watchy" stop >/dev/null 2>&1; started=$SECONDS
succeeds "watchy start directly after watchy stop" '"is_new":true' "$watchy" --json start
check "the service runs again (after $((SECONDS - started)) seconds)" state_is running
check "and it is what answers" answers_as_service
succeeds "watchy start again" '"is_new":false' "$watchy" --json start
before=$(main_pid)
succeeds "watchy start with a socket" '"is_new":true' "$watchy" --json --socket "$work/own.sock" start
check "the service is still the same" test "$(main_pid)" = "$before"
succeeds "its daemon stops" '"was_running":true' "$watchy" --json --socket "$work/own.sock" stop
check "the service still answers" answers_as_service
launchctl bootout "$target"; within 60 not_loaded
succeeds "watchy start loads a service that isn't loaded" '"is_new":true' "$watchy" --json start
check "and it is what answers now" answers_as_service

echo "--- A daemon that takes long to stop"
cat > "$work/ignore-term" <<EOF2
#!/bin/sh
trap '' TERM
touch '$work/ignores-term'
n=0; while [ \$n -lt 150 ]; do sleep 0.2; n=\$((n + 1)); done
EOF2
chmod +x "$work/ignore-term"
succeeds "trigger" "" "$watchy" watchman -- trigger "$work/root" slow '*.slow' -- "$work/ignore-term"
echo 1 > "$work/root/a.slow"
check "the trigger runs" within 20 test -e "$work/ignores-term"
started=$SECONDS
launchctl bootout "$target"; echo "      launchctl bootout ended with $? after $((SECONDS - started)) seconds"
within 60 not_loaded; echo "      the service was gone after $((SECONDS - started)) seconds"
succeeds "watchy start" "" "$watchy" --json start
rm -f "$work/ignores-term"; echo 2 > "$work/root/b.slow"
check "the trigger runs again" within 20 test -e "$work/ignores-term"
started=$SECONDS
succeeds "uninstall while it runs" '"status":"removed"' "$watchy" --json uninstall --no-watchman
echo "      after $((SECONDS - started)) seconds"
check "no file" absent "$plist"
check "launchd has forgotten it" not_loaded
"$watchy" --json install --no-watchman >/dev/null
succeeds "the trigger is deleted" "" "$watchy" watchman -- trigger-del "$work/root" slow

echo "--- A daemon that keeps failing"
config=$XDG_CONFIG_HOME/watchy/config.toml
mkdir -p "$(dirname "$config")"; echo 'this is [ no config' > "$config"
kill -KILL "$(main_pid)"
check "launchd waits to start it again" within 30 state_is "spawn scheduled"
within 30 grep -qF "$config" "$log"
check "the log names the config file" grep -qF "$config" "$log"
within 30 state_is "spawn scheduled"
succeeds "watchy stop" '"was_running":true' "$watchy" --json stop
check "launchd has unloaded it" not_loaded
check "the file is still there" present "$plist"
check "launchd starts it at the next login" test "$(plutil -extract RunAtLoad raw "$plist")" = true
succeeds "watchy stop again" '"was_running":false' "$watchy" --json stop
sleep 15
check "it's still unloaded 15 seconds later" not_loaded
check "no process runs" no_process
rm -f "$config"
succeeds "watchy start with a repaired config file" '"is_new":true' "$watchy" --json start
check "the daemon that answers is the service" answers_as_service

echo "--- Uninstallation"
# nothing_left LABEL
nothing_left() {
    check "$1: no file" absent "$plist"
    check "$1: launchd has forgotten it" not_loaded
    check "$1: no process" within 10 no_process
}
succeeds "uninstall" '"status":"removed"' "$watchy" --json uninstall --no-watchman
nothing_left "after uninstall"
check "the saved watches are still there" test -n "$(find "$XDG_STATE_HOME" -name state -size +0)"
succeeds "uninstall twice" '"status":"absent"' "$watchy" --json uninstall --no-watchman
succeeds "watchy start without a service" '"is_new":true' env GIT_DIR=/nowhere WATCHY_LIVE_SECRET=1 "$watchy" --json start
check "no service was started" not_loaded
"$watchy" stop >/dev/null 2>&1

echo "--- A deleted file"
succeeds "install" '"status":"installed"' "$watchy" --json install --no-watchman
rm -f "$plist"
succeeds "install with another PATH after that" '"status":"installed"' env PATH="$PATH:/another" "$watchy" --json install --no-watchman
check "the daemon that answers is the service" answers_as_service
check "it has the new PATH" bash -c 'launchctl print "$1" | grep -qF "PATH => $2:/another"' - "$target" "$PATH"
rm -f "$plist"
succeeds "uninstall without the file" '"status":"removed"' "$watchy" --json uninstall --no-watchman
nothing_left "after that"

echo "--- A daemon that crashes at startup"
lock=$("$watchy" socket).lock
rm -f "$lock"; mkdir "$lock"
started=$SECONDS
refused "install with a daemon that crashes" "its daemon has ended" "$watchy" install --no-watchman
check "it fails in under 5 seconds" test $((SECONDS - started)) -lt 5
check "the log says why" grep -qF "$lock" "$log"
rmdir "$lock"
nothing_left "after the crash"

echo "--- A path with special characters"
watchy=$odd
succeeds "install" '"status":"installed"' "$watchy" --json install --no-watchman
check "the daemon that answers is the service" answers_as_service
check "it runs that program" test "$(printed program)" = "$odd"
succeeds "uninstall" '"status":"removed"' "$watchy" --json uninstall --no-watchman
nothing_left "after the second uninstall"

echo
echo "$passes passed, $failures failed"
[ "$failures" = 0 ]
