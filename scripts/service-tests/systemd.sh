#!/bin/bash
# SPDX-License-Identifier: MPL-2.0

# systemd.sh WATCHY: checks `watchy install` and `uninstall` with a real systemd user manager.
#
# Run it as an ordinary user who is logged in directly (such as over SSH), on a machine where watchy
# isn't in use. Its state goes to a temporary directory in $HOME. The unit has to go to the real
# directory, ~/.config/systemd/user, because that's the one that the user manager reads.
set -u
[ $# = 1 ] && [ -x "$1" ] || { echo "usage: systemd.sh PATH-OF-WATCHY" >&2; exit 2; }
[ "$(id -u)" != 0 ] || { echo "run this as an ordinary user" >&2; exit 2; }
original=$(realpath "$1")
unit=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/watchy.service
wanted=$(dirname "$unit")/default.target.wants/watchy.service
sc() { systemctl --user "$@"; }
sc show --property=Version >/dev/null || { echo "there is no user manager" >&2; exit 2; }
if [ -e "$unit" ] || [ -L "$unit" ] || [ -n "$(sc show --property=FragmentPath --value watchy.service)" ]; then
    echo "watchy.service exists already, so nothing was tested" >&2; exit 2
fi

work=$(mktemp -d "$HOME/watchy-live.XXXXXX") || exit 2
export XDG_STATE_HOME=$work/state
mkdir -p "$work/bin" "$work/my 100% bin" "$work/path 5% dir" "$work/root" "$work/other-config"
cp "$original" "$work/bin/watchy"; cp "$original" "$work/my 100% bin/watchy"
plain=$work/bin/watchy; odd="$work/my 100% bin/watchy"; watchy=$plain
export PATH="$work/path 5% dir:$PATH"
export WATCHY_LIVE_SECRET=from-the-installing-shell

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
state_is() { [ "$(sc show --property=ActiveState --value watchy.service)" = "$1" ]; }
main_pid() { sc show --property=MainPID --value watchy.service; }
daemon_pid() { "$watchy" watchman --no-spawn get-pid 2>/dev/null | tr -d ' \n' | sed -n 's/.*"pid":\([0-9]*\).*/\1/p'; }
answers_as_service() { local pid; pid=$(daemon_pid); [ -n "$pid" ] && [ "$pid" = "$(main_pid)" ]; }
waits_for_restart() { [ "$(sc show --property=SubState --value watchy.service)" = auto-restart ]; }
is_another_process() { answers_as_service && [ "$(main_pid)" != "$1" ]; }
no_process() { ! pgrep -u "$(id -u)" -f "^$work/.*/watchy" >/dev/null; }

cleanup() {
    [ ! -e "$unit" ] || "$watchy" uninstall --no-watchman >/dev/null 2>&1
    "$plain" stop >/dev/null 2>&1
    if [ -e "$unit" ] && grep -qF "$work" "$unit"; then
        sc disable --now watchy.service >/dev/null 2>&1; rm -f "$unit"; sc daemon-reload
    fi
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

echo "--- Refused installations"
mkdir -p "$(dirname "$unit")"
printf '[Unit]\nDescription=foreign\n' > "$unit"; cp "$unit" "$work/foreign"; sc daemon-reload
refused "install over a foreign unit" "wasn't installed by watchy" "$watchy" install --no-watchman
refused "uninstall of a foreign unit" "wasn't installed by watchy" "$watchy" uninstall --no-watchman
check "the foreign unit is unchanged" cmp "$unit" "$work/foreign"
rm -f "$unit"; sc daemon-reload

succeeds "a daemon of its own starts" "" "$watchy" start
refused "install while another daemon runs" "Stop it with \`watchy stop\`" "$watchy" install --no-watchman
check "no unit was left" absent "$unit"
succeeds "the daemon of its own stops" "" "$watchy" stop

refused "install with a relative entry in PATH" "isn't an absolute path" env PATH="$PATH:bin" "$watchy" install --no-watchman
mkdir "$work/decoy"; printf '#!/bin/sh\ntouch "%s/decoy-ran"\n' "$work" > "$work/decoy/systemctl"; chmod +x "$work/decoy/systemctl"
refused "install with . in PATH" "isn't an absolute path" env -C "$work/decoy" PATH=".:$PATH" "$watchy" install --no-watchman
check "it ran nothing from there" absent "$work/decoy-ran"
refused "install with --socket" "Leave out \`--socket\`" "$watchy" --socket="$work/sock" install --no-watchman
refused "install where systemd doesn't look" "XDG_CONFIG_HOME" env XDG_CONFIG_HOME="$work/other-config" "$watchy" install --no-watchman
check "that unit was removed again" absent "$work/other-config/systemd/user/watchy.service"
refused "install without a user manager" "XDG_RUNTIME_DIR isn't set" env -u XDG_RUNTIME_DIR -u DBUS_SESSION_BUS_ADDRESS "$watchy" install --no-watchman
check "still no unit" absent "$unit"

echo "--- Installation"
succeeds "install" '"status":"installed"' "$watchy" --json install --no-watchman
check "the service is active" state_is active
check "the service is enabled" sc is-enabled watchy.service
check "the daemon that answers is the service" answers_as_service
succeeds "status" "" "$watchy" daemon-status
pid=$(main_pid)
succeeds "a second identical install" '"status":"already_installed"' "$watchy" --json install --no-watchman
check "the daemon wasn't restarted" test "$(main_pid)" = "$pid"
refused "install with another PATH" "watchy uninstall" env PATH="$PATH:/another" "$watchy" install --no-watchman

echo "--- Environment"
cat > "$work/print-env" <<EOF
#!/bin/sh
env > '$work/env.new' && mv '$work/env.new' '$work/env'
EOF
chmod +x "$work/print-env"
succeeds "watch" "" "$watchy" watch "$work/root"
succeeds "trigger" "" "$watchy" watchman -- trigger "$work/root" env '*.txt' -- "$work/print-env"
echo 1 > "$work/root/a.txt"
check "the trigger runs" within 20 present "$work/env"
check "the trigger has the PATH of the shell" grep -qxF "PATH=$PATH" "$work/env"
check "the trigger doesn't have other variables of the shell" bash -c '! grep -q WATCHY_LIVE_SECRET "$1"' - "$work/env"

echo "--- Life"
pid=$(main_pid); kill -KILL "$pid"
check "a killed daemon comes back" within 30 is_another_process "$pid"
succeeds "it still has its watch" "$work/root" "$watchy" --json list
succeeds "watchy stop" '"was_running":true' "$watchy" --json stop
check "the service is inactive" within 10 state_is inactive
sleep 8
check "it stays stopped" state_is inactive
check "it starts again" sc start watchy.service
check "it answers again" within 20 answers_as_service
"$watchy" stop >/dev/null 2>&1; within 10 state_is inactive
succeeds "install starts a stopped service" '"status":"already_installed"' "$watchy" --json install --no-watchman
check "and it answers" answers_as_service
"$watchy" stop >/dev/null 2>&1; within 10 state_is inactive
succeeds "watchy start starts the service" '"is_new":true' "$watchy" --json start
check "the service is active again" state_is active
check "and it is what answers" answers_as_service
succeeds "watchy start again" '"is_new":false' "$watchy" --json start
before=$(main_pid)
succeeds "watchy start with a socket" '"is_new":true' "$watchy" --json --socket "$work/own.sock" start
check "the service is still the same" test "$(main_pid)" = "$before"
succeeds "its daemon stops" '"was_running":true' "$watchy" --json --socket "$work/own.sock" stop
check "the service still answers" answers_as_service

echo "--- Uninstallation"
# nothing_left LABEL
nothing_left() {
    check "$1: no unit" absent "$unit"
    check "$1: not enabled" absent "$wanted"
    check "$1: systemd has forgotten it" test "$(sc show --property=LoadState --value watchy.service)" = not-found
    check "$1: no process" within 10 no_process
}
succeeds "uninstall" '"status":"removed"' "$watchy" --json uninstall --no-watchman
nothing_left "after uninstall"
check "the saved watches are still there" test -n "$(find "$XDG_STATE_HOME" -name state -size +0)"
succeeds "uninstall twice" '"status":"absent"' "$watchy" --json uninstall --no-watchman
succeeds "watchy start without a service" '"is_new":true' env GIT_DIR=/nowhere WATCHY_LIVE_SECRET=1 "$watchy" --json start
check "no service was started" state_is inactive
own=$("$watchy" --json daemon-status | grep -o '"process_id":[0-9]*' | head -1 | grep -o '[0-9]*')
check "its environment is clean" bash -c '[ -n "$1" ] && ! tr "\0" "\n" < /proc/$1/environ | grep -qE "^(GIT_DIR|WATCHY_LIVE_SECRET)="' - "$own"
"$watchy" stop >/dev/null 2>&1

echo "--- A deleted unit"
succeeds "install" '"status":"installed"' "$watchy" --json install --no-watchman
rm -f "$unit"
refused "uninstall without the unit names the commands" "systemctl --user disable --now watchy.service" "$watchy" uninstall --no-watchman
sc disable --now watchy.service >/dev/null 2>&1; sc daemon-reload
nothing_left "after these commands"

echo "--- A daemon that crashes at startup"
lock=$("$watchy" socket).lock
rm -f "$lock"; mkdir "$lock"
started=$SECONDS
refused "install with a daemon that crashes" "its daemon has ended" "$watchy" install --no-watchman
check "it fails in under 5 seconds" test $((SECONDS - started)) -lt 5
rmdir "$lock"
nothing_left "after the crash"

echo "--- A service that keeps failing"
config=$work/config.toml
: > "$config"
succeeds "install with a config file" '"status":"installed"' "$watchy" --json --config-file "$config" install --no-watchman
echo "this isn't TOML" > "$config"
kill -KILL "$(main_pid)"
sleep 6
check "the daemon can't start again, and systemd waits for the next attempt" within 10 waits_for_restart
succeeds "watchy stop between two attempts" '"was_running":true' "$watchy" --json stop
check "nothing is planned any more" state_is inactive
sleep 8
check "it is still stopped" state_is inactive
check "no process" no_process
succeeds "watchy stop again" '"was_running":false' "$watchy" --json stop
: > "$config"
succeeds "watchy start works again" '"is_new":true' "$watchy" --json start
succeeds "uninstall" '"status":"removed"' "$watchy" --json uninstall --no-watchman
nothing_left "after the failing service"

echo "--- One command for everything"
link=$work/bin/watchman
both_refused() { printf '"service":{"file":null,"status":"skipped"},"watchman":{"file":"%s","reason":"%s","status":"failed"}' "$link" "$1"; }
both() { printf '"service":{"file":"%s","status":"%s"},"watchman":' "$unit" "$1"; }
refused "install without watchman's directory in PATH" "$(both_refused not_in_path)" "$watchy" --json install
refused "it says how to leave watchman out" "watchy install --no-watchman" "$watchy" install
nothing_left "after a refused installation"
refused "a directory that was asked for has to work" "isn't in PATH" "$watchy" install --watchman-dir "$work/bin"
check "no watchman" absent "$link"
succeeds "install without watchman" "$(both installed)" "$watchy" --json install --no-watchman
succeeds "uninstall" "Your settings, saved watches and triggers are unchanged." "$watchy" uninstall
nothing_left "after that"
old_path=$PATH; PATH="$work/bin:$PATH"
chmod 500 "$work/bin"
refused "install where nothing can be created" "can't create" "$watchy" install
refused "it says why" '"reason":"cannot_create","status":"failed"' "$watchy" --json install
echo "      shown to people:"; "$watchy" install 2>&1 | sed 's/^/      /'
chmod 700 "$work/bin"
check "the service is installed anyway" answers_as_service
check "no watchman" absent "$link"
succeeds "install with watchman" "/bin/watchman." "$watchy" install
check "watchman is a symlink to watchy" test "$(readlink "$link")" = "$watchy"
succeeds "clients find the service" "$XDG_STATE_HOME" watchman get-sockname
succeeds "install twice" '"status":"already_installed"},"watchman":' "$watchy" --json install
echo "      shown to people:"; "$watchy" install 2>&1 | sed 's/^/      /'
succeeds "uninstall both" '"status":"removed"},"watchman":' "$watchy" --json uninstall
nothing_left "after both"
check "no watchman any more" absent "$link"
check "watchy is still there" test -x "$watchy"
succeeds "uninstall twice" '"status":"absent"},"watchman":' "$watchy" --json uninstall
ln -s /nowhere "$link"
refused "install beside a foreign watchman" "Nothing was changed" "$watchy" install
nothing_left "after that refusal"
succeeds "install without it" "Installed and started" "$watchy" install --no-watchman
succeeds "uninstall beside a foreign watchman" "was left in place because" "$watchy" uninstall
check "the foreign watchman is unchanged" test "$(readlink "$link")" = /nowhere
rm "$link"; PATH=$old_path

echo "--- A path with a space and a percent sign"
watchy=$odd
succeeds "install" '"status":"installed"' "$watchy" --json install --no-watchman
check "the daemon that answers is the service" answers_as_service
check "it runs that program" test "$(readlink "/proc/$(main_pid)/exe")" = "$odd"
succeeds "uninstall" '"status":"removed"' "$watchy" --json uninstall --no-watchman
nothing_left "after the second uninstall"

echo
echo "$passes passed, $failures failed"
[ "$failures" = 0 ]
