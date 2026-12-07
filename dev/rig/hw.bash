# The real-hardware target of dev/rig/rig, sourced by it for `rig --hw`.
# The build under test runs as the test user driftrig on a spare virtual
# terminal, from the unit dev/rig/hw-setup installs; every command reaches
# it through sudo. dev/docs/rig.md has the how-to and the rules.

HW_USER=driftrig
HW_HOME=/var/lib/driftwm-rig
HW_BIN_DIR=/opt/driftwm-rig/bin
HW_BIN=$HW_BIN_DIR/driftwm
HW_UNIT=driftwm-rig.service
HW_WATCH_UNIT=driftwm-rig-watch.service
HW_LOG=/var/log/driftwm-rig/driftwm.log
HW_LIBEXEC=/usr/local/libexec/driftwm-rig
HW_STATE=$STATE/hw
SYSTEMCTL=/usr/bin/systemctl
# Beside dev/rig/ rather than under $REPO, so a copy of dev/ alone works.
ANALYZE=$RIG/../scripts/tracy_analyze.py
HW_CONFIG='autostart = []

[xwayland]
enabled = false
'
# Runs as driftrig: its runtime dir is its own, so the live display is
# read there. A compositor holds the lock beside its socket; a socket left
# by one that died does not count. Every tool here, and in every command
# this file runs as driftrig, goes by its full path: the build under test
# owns the first directory of the PATH.
HW_PRELUDE='cd ~ || exit 1
for socket in "$XDG_RUNTIME_DIR"/wayland-*; do
    [[ -S $socket ]] || continue
    if ! /usr/bin/flock -n "$socket.lock" /usr/bin/true 2>/dev/null; then
        export WAYLAND_DISPLAY=${socket##*/}
        break
    fi
done
exec /usr/bin/timeout -k 5 "$1" /usr/bin/bash -c "$2"'

hw_usage() {
    cat <<'EOF'
usage: rig --hw COMMAND [ARGS]

The real-hardware target: the build under test runs as the test user
driftrig on a spare VT of this machine. Set up once as dev/docs/rig.md describes;
start a run only when the machine's owner has said it is free.

  doctor                     check the setup, what runs need and the VTs
  up [--bin PATH]            install PATH (default target/debug/driftwm) and
                             start it on the rig's VT
  status                     exit 0 when a run is up and in front
  restart [--keep-state]     stop and start again; clears saved session state
                             unless --keep-state
  sh CMD...                  run CMD in the session as driftrig
  msg ARGS...                driftwm msg ARGS in the session
  logs [--prev] [-n N]       the compositor's log of this run (or the one
                             before), control characters stripped
  shot NAME [--output NAME]  grim inside the session (NAME.png or NAME.ppm)
                             into the artifacts directory
  test [--bin PATH] [PYTEST ARGS]
                             run dev/rig/scenarios with --hw; starts a run
                             when none is up and stops only a run it started
  profile LOAD [--seconds N] [--bin PATH] [--compare DIR]
                             a Tracy capture of a profiled build (default
                             target/release/driftwm, built with
                             tracy-client/only-localhost) under a load, its
                             analysis, and optionally DIR's numbers beside it;
                             the load's setup phase, when it has one, runs
                             first, outside the capture
  down                       stop the run; the screen goes back to the VT it
                             came from if the rig's VT is still in front

A run aborts, and stops, as soon as the foreground VT leaves the rig's.
Environment: RIG_TIMEOUT (for sh and msg), RIG_ARTIFACTS, RIG_TEST_TIMEOUT
and RIG_SETUP_TIMEOUT as for the VM.
EOF
}

hw_uid() {
    id -u "$HW_USER" 2>/dev/null || die "no test user $HW_USER: run driftwm-rig-setup install (dev/docs/rig.md)"
}

# as_rig SECONDS CMD: CMD as driftrig in the session's environment, stdin
# passed through. Timed out twice: killing sudo does not reach its child.
# SHELL: a terminal started without a command runs it, and driftrig's own
# login shell is nologin.
as_rig() {
    local seconds=$1 command=$2 uid
    uid=$(hw_uid)
    (cd / && timeout --foreground -k 5 "$seconds" sudo -n -u "$HW_USER" -- /usr/bin/env -i \
        HOME="$HW_HOME" USER="$HW_USER" LOGNAME="$HW_USER" SHELL=/usr/bin/bash \
        PATH="$HW_BIN_DIR:/usr/local/bin:/usr/bin:/bin" LANG=C.UTF-8 \
        XDG_RUNTIME_DIR="/run/user/$uid" XDG_SESSION_TYPE=wayland \
        /usr/bin/bash -c "$HW_PRELUDE" bash "$seconds" "$command")
}

hw_lock() {
    [[ -n ${HW_LOCKED-} ]] && return
    mkdir -p "$HW_STATE"
    chmod 700 "$HW_STATE"
    exec 8>>"$HW_STATE/lock"
    flock -n 8 || die "another rig --hw up, test or profile is running"
    HW_LOCKED=1
}

foreground_vt() {
    local vt
    vt=$(cat /sys/class/tty/tty0/active)
    echo "${vt#tty}"
}

hw_vt() {
    local path
    path=$(timeout 10 systemctl show -p TTYPath --value "$HW_UNIT" 2>/dev/null)
    [[ $path =~ ^/dev/tty([0-9]+)$ ]] || die "no rig unit $HW_UNIT: run driftwm-rig-setup install (dev/docs/rig.md)"
    echo "${BASH_REMATCH[1]}"
}

read_unit() {
    local line
    UNIT_ACTIVE=unknown UNIT_INVOCATION=
    while IFS= read -r line; do
        case $line in
            ActiveState=*) UNIT_ACTIVE=${line#*=} ;;
            InvocationID=*) UNIT_INVOCATION=${line#*=} ;;
        esac
    done < <(timeout 10 systemctl show -p ActiveState -p InvocationID "$HW_UNIT" 2>/dev/null)
}

# proc_start PID: when PID started (field 22 of its stat), which tells it
# from a later process given the same number.
proc_start() {
    local stat
    stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
    # shellcheck disable=SC2086
    set -- ${stat##*) }
    echo "${20}"
}

# A restart takes the run down on purpose for a moment; the watchers leave
# it alone while the restart that does it is alive.
restarting() {
    local pid start
    read -r pid start 2>/dev/null <"$HW_STATE/restarting" || return 1
    [[ $pid =~ ^[0-9]+$ && -n $start && $(proc_start "$pid") == "$start" ]]
}

abort_run() {
    say "$1"
    hw_down || true
    exit 1
}

# Every command that touches the session runs only while the run is up AND
# on screen. A VT away from the rig's on two looks in a row, within one run,
# means someone switched away: the run aborts, and nothing switches back.
need_run() {
    local vt first
    vt=$(hw_vt)
    read_unit
    [[ $UNIT_ACTIVE == active ]] || die "no rig run is up ($HW_UNIT is $UNIT_ACTIVE): rig --hw up"
    [[ $(foreground_vt) == "$vt" ]] && return 0
    first=$UNIT_INVOCATION
    sleep 0.5
    read_unit
    if [[ $UNIT_ACTIVE == active && $UNIT_INVOCATION == "$first" && $(foreground_vt) != "$vt" ]]; then
        abort_run "the foreground VT left the rig's (someone switched away): aborting the run"
    fi
    [[ $UNIT_ACTIVE == active ]] || die "the run ended ($HW_UNIT is $UNIT_ACTIVE)"
}

# hw_watch PID: wait for PID (a process group leader) to exit. Once the
# foreground VT has left the rig's, or the run has ended under it, end
# PID's group instead, set WATCH_REASON and return 1.
hw_watch() {
    local pid=$1 vt away=0 ended=0 last= reason= i
    WATCH_REASON=
    vt=$(hw_vt)
    while kill -0 "$pid" 2>/dev/null; do
        sleep 0.5
        if restarting; then
            away=0 ended=0
            continue
        fi
        read_unit
        if [[ $UNIT_ACTIVE == active ]]; then
            ended=0
            if [[ $(foreground_vt) == "$vt" ]]; then
                away=0
            else
                [[ $UNIT_INVOCATION == "$last" ]] || away=0
                last=$UNIT_INVOCATION
                if ((++away >= 2)); then
                    reason="the foreground VT left the rig's (someone switched away): aborting the run"
                    break
                fi
            fi
        elif [[ $UNIT_ACTIVE == inactive || $UNIT_ACTIVE == failed ]]; then
            away=0
            if ((++ended >= 2)); then
                reason="the run ended ($HW_UNIT is $UNIT_ACTIVE): aborting"
                break
            fi
        fi
    done
    [[ -n $reason ]] || return 0
    kill -TERM -- "-$pid" 2>/dev/null || true
    for ((i = 0; i < 20; i++)); do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
    done
    kill -KILL -- "-$pid" 2>/dev/null || true
    WATCH_REASON=$reason
    return 1
}

# In a subshell: hw_logs dies when it cannot read the log.
hw_log_tail() {
    say "the end of $HW_LOG:"
    (hw_logs -n 30) >&2 || true
}

wait_ready() {
    local deadline=$((SECONDS + $1))
    while ((SECONDS < deadline)); do
        as_rig 10 "$HW_BIN msg state" </dev/null >/dev/null 2>&1 && return 0
        read_unit
        [[ $UNIT_ACTIVE == active ]] || die "the run ended while starting ($HW_UNIT is $UNIT_ACTIVE)"
        sleep 0.2
    done
    die "driftwm did not answer within $1 s"
}

# Nothing a run leaves in driftrig's home or beside the binary reaches the
# next run: a file planted there could stand in for a tool.
wipe_rig() {
    as_rig 60 "/usr/bin/chmod -R u+rwX -- ~ $HW_BIN_DIR &&
        /usr/bin/find ~ $HW_BIN_DIR -mindepth 1 -delete && /usr/bin/chmod 0755 $HW_BIN_DIR" </dev/null ||
        die "emptying $HW_HOME and $HW_BIN_DIR failed"
}

# The binary is written in place by driftrig: one moved in would keep the
# label it was made with and fail to start under SELinux. The caller hashes
# it, the file being world-readable: nothing of driftrig's vouches for it.
install_bin() {
    local bin=$1 want got
    want=$(sha256sum "$bin" | cut -d' ' -f1)
    wipe_rig
    as_rig 120 "/usr/bin/cat > $HW_BIN.new && /usr/bin/chmod 0755 $HW_BIN.new && /usr/bin/mv -f $HW_BIN.new $HW_BIN" <"$bin" ||
        die "writing $HW_BIN failed"
    got=$(sha256sum "$HW_BIN" | cut -d' ' -f1)
    [[ $got == "$want" ]] || die "the installed binary hashes to ${got:-nothing}, expected $want"
    echo "$got" >"$HW_STATE/session.sha256"
    say "installed $bin as $HW_BIN, sha256 $got"
}

clear_state() {
    as_rig 30 '/usr/bin/rm -rf ~/.local/state/driftwm' </dev/null || die "clearing driftrig's saved session state failed"
}

linger_off() {
    [[ ! -e /var/lib/systemd/linger/$HW_USER ]]
}

hw_start() {
    foreground_vt >"$HW_STATE/start-vt"
    timeout 90 sudo -n "$SYSTEMCTL" start "$HW_UNIT" || die "$HW_UNIT did not start"
    wait_ready 30
    [[ $(foreground_vt) == "$(hw_vt)" ]] || die "the run started but tty$(hw_vt) is not in front"
}

hw_up() {
    local bin= t0 vt out
    while (($#)); do
        case $1 in
            --bin) bin=${2:?--bin needs a path}; shift 2 ;;
            *) die "up: unknown argument $1" ;;
        esac
    done
    hw_lock
    vt=$(hw_vt)
    hw_uid >/dev/null
    linger_off || die "$HW_USER lingers, so its processes would outlive a run: sudo loginctl disable-linger $HW_USER"
    read_unit
    [[ $UNIT_ACTIVE == inactive || $UNIT_ACTIVE == failed ]] ||
        die "a rig run is up ($HW_UNIT is $UNIT_ACTIVE): rig --hw down first"
    bin=$(resolve_bin "$bin")

    UP_DONE=0
    trap '[[ $UP_DONE == 1 ]] || { say "up failed, stopping the run"; hw_down >/dev/null 2>&1 || true; hw_log_tail; }' EXIT
    t0=$(now_ms)
    install_bin "$bin"
    out=$(printf '%s' "$HW_CONFIG" | as_rig 60 "/usr/bin/mkdir -p ~/.config/driftwm &&
        /usr/bin/cat > ~/.config/driftwm/config.toml &&
        $HW_BIN --check-config --config ~/.config/driftwm/config.toml" 2>&1) ||
        die "writing the base config failed: $out"
    [[ $(tail -n 1 <<<"$out") == "Config OK" ]] || die "the base config is not clean: $out"
    hw_start
    UP_DONE=1
    say "driftwm answering on tty$vt after $(($(now_ms) - t0)) ms (the run started from tty$(cat "$HW_STATE/start-vt"))"
}

unit_down() {
    read_unit
    [[ $UNIT_ACTIVE == inactive || $UNIT_ACTIVE == failed ]]
}

# A build can push its stop timeout back for ever. The watch unit kills it
# 8 s into a stop; past 15 s, every process of driftrig goes, the build
# with them. Then a wait for the watch unit's own stop, so a start right
# after starts a new one.
stop_run() {
    local i
    timeout 15 sudo -n "$SYSTEMCTL" stop "$HW_UNIT" || true
    if ! unit_down; then
        say "the run has not stopped after 15 s: killing every process of $HW_USER"
        timeout 10 sudo -n -u "$HW_USER" /usr/bin/kill -KILL -1 || true
        for ((i = 0; i < 100; i++)); do
            unit_down && break
            sleep 0.1
        done
        unit_down || return 1
    fi
    for ((i = 0; i < 30; i++)); do
        [[ $(timeout 10 systemctl show -p ActiveState --value "$HW_WATCH_UNIT" 2>/dev/null) =~ ^(inactive|failed)$ ]] && break
        sleep 0.1
    done
    return 0
}

hw_down() {
    if ! stop_run; then
        say "stopping $HW_UNIT failed; the foreground VT is tty$(foreground_vt)"
        return 1
    fi
    say "down; the foreground VT is tty$(foreground_vt)"
}

hw_restart() {
    local keep=0 x y
    while (($#)); do
        case $1 in
            --keep-state) keep=1 ;;
            *) die "restart: unknown argument $1" ;;
        esac
        shift
    done
    need_run
    y=$(cat "$HW_STATE/start-vt" 2>/dev/null || echo unknown)
    echo "$$ $(proc_start $$)" >"$HW_STATE/restarting"
    RESTART_DONE=0
    trap 'rm -f "$HW_STATE/restarting"
        [[ $RESTART_DONE == 1 ]] || { say "restart failed, stopping the run"; hw_down >/dev/null 2>&1 || true; hw_log_tail; }' EXIT
    stop_run || die "stopping $HW_UNIT failed"
    x=$(foreground_vt)
    echo "foreground VT between the runs: $x (the run started from $y)"
    [[ $x == "$y" ]] || die "the screen did not go back to tty$y between the runs"
    ((keep)) || clear_state
    hw_start
    RESTART_DONE=1
    say "restarted"
}

hw_status() {
    local vt fg
    vt=$(hw_vt)
    read_unit
    if [[ $UNIT_ACTIVE == inactive || $UNIT_ACTIVE == failed ]]; then
        echo "down"
        return 1
    fi
    fg=$(foreground_vt)
    echo "unit: $UNIT_ACTIVE"
    echo "invocation: $UNIT_INVOCATION"
    echo "rig VT: tty$vt"
    echo "start VT: tty$(cat "$HW_STATE/start-vt" 2>/dev/null || echo unknown)"
    echo "foreground VT: tty$fg"
    echo "sha256: $(cat "$HW_STATE/session.sha256" 2>/dev/null || echo unknown)"
    if [[ $UNIT_ACTIVE != active ]]; then
        echo "the run is $UNIT_ACTIVE"
        return 1
    fi
    if [[ $fg != "$vt" ]]; then
        echo "tty$fg is in front, not the rig's tty$vt"
        return 1
    fi
}

hw_sh() {
    (($#)) || die "sh: give a command"
    need_run
    as_rig "${RIG_TIMEOUT:-600}" "$*"
}

hw_msg() {
    need_run
    as_rig "${RIG_TIMEOUT:-60}" "$HW_BIN msg $(printf '%q ' "$@")" </dev/null
}

# Window titles land in the log, so everything but text goes: escape
# sequences and every control character but newline and tab.
hw_logs() {
    local file=$HW_LOG count=
    while (($#)); do
        case $1 in
            --prev) file=$HW_LOG.prev ;;
            -n) count=${2:?-n needs a number}; shift ;;
            *) die "logs: unknown argument $1" ;;
        esac
        shift
    done
    [[ -z $count || $count =~ ^[0-9]+$ ]] || die "logs: -n takes a whole number"
    [[ -r $file ]] || die "cannot read $file: no run yet, or driftwm-rig-setup was run for another user"
    python3 -I -c '
import re, sys
data = open(sys.argv[1], "rb").read()
data = re.sub(rb"\x1b(\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)?|[@-_])?", b"", data)
text = re.sub("[\x00-\x08\x0b-\x1f\x7f-\x9f]", "", data.decode("utf-8", "replace"))
lines = text.splitlines(keepends=True)
if sys.argv[2]:
    lines = lines[-int(sys.argv[2]):] if int(sys.argv[2]) else []
sys.stdout.write("".join(lines))' "$file" "$count"
}

hw_shot() {
    local name=${1:?shot: give a NAME} output= format path
    shift
    if (($#)); then
        [[ $1 == --output ]] || die "shot: unknown argument $1"
        output=${2:?--output needs an output name}
        [[ $output =~ ^[A-Za-z0-9._-]+$ ]] || die "shot: not an output name: $output"
    fi
    need_run
    check_name "$name" shot
    case $name in
        *.ppm) format=ppm ;;
        *.png) format=png ;;
        *) name=$name.png format=png ;;
    esac
    path=$(artifacts_dir)/$name
    if ! as_rig 30 "/usr/bin/grim -t $format ${output:+-o $output} -" </dev/null >"$path.part"; then
        rm -f "$path.part"
        die "grim failed"
    fi
    mv -f "$path.part" "$path"
    echo "$path"
}

# Test runs and profiles are directories of their own under RIG_ARTIFACTS,
# when it is set, so a checkout that cannot be written still works.
runs_dir() {
    local dir=${RIG_ARTIFACTS:-$REPO/target/rig}
    mkdir -p "$dir"
    readlink -f "$dir"
}

hw_test() {
    local bin= booted=0 status=0 run pid tee_pid want
    if [[ ${1:-} == --bin ]]; then
        bin=${2:?--bin needs a path}
        shift 2
    fi
    bin=$(resolve_bin "$bin")
    hw_lock
    read_unit
    if [[ $UNIT_ACTIVE != active ]]; then
        hw_up --bin "$bin"
        booted=1
        trap 'hw_down' EXIT
    else
        need_run
        want=$(sha256sum "$bin" | cut -d' ' -f1)
        [[ $(cat "$HW_STATE/session.sha256" 2>/dev/null) == "$want" ]] ||
            die "the run that is up is not $bin, and real hardware gets one compositor per run: rig --hw down first"
    fi
    run=$(runs_dir)/$(date +%Y%m%d-%H%M%S)-hw
    mkdir -p "$run"
    say "artifacts: $run"
    # pytest leads a process group of its own (timeout's), so an abort can
    # end it with every rig command it is waiting on; tee -i outlives a
    # Ctrl-C, so pytest's own teardown is still logged.
    mkfifo "$run/.output"
    tee -i "$run/pytest.log" <"$run/.output" &
    tee_pid=$!
    # Unbuffered, so an aborted run still leaves its log. RIG_TEST: a run
    # that goes down mid-test fails the scenarios, not skips them.
    RIG_ARTIFACTS=$run RIG_TEST=1 PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1 timeout -k 10 "${RIG_TEST_TIMEOUT:-3600}" \
        python3 -m pytest -p no:cacheprovider "$RIG/scenarios" --hw \
        --junitxml="$run/junit.xml" "$@" >"$run/.output" 2>&1 </dev/null &
    pid=$!
    # timeout hands a Ctrl-C on to pytest, which then runs its teardown.
    trap 'kill -INT "$pid" 2>/dev/null || true' INT
    hw_watch "$pid" || true
    wait "$pid" || status=$?
    trap - INT
    wait "$tee_pid" || true
    rm -f "$run/.output"
    if [[ -n $WATCH_REASON ]]; then
        say "$WATCH_REASON"
        status=1 booted=1
    fi
    if ((booted)); then
        trap - EXIT
        hw_down || true
    fi
    (hw_logs) >"$run/driftwm.log" 2>&1 || true
    exit "$status"
}

# Tracy listens on every interface and announces itself to the whole
# network unless told otherwise; a profiled build must do neither here.
# Every socket on the port must be driftrig's too: the capture talks to
# whatever listens there.
check_tracy_loopback() {
    local i lines uid line address
    uid=$(hw_uid)
    for ((i = 0; i < 50; i++)); do
        lines=$(ss -Hltne "sport = :$TRACY_PORT")
        [[ -n $lines ]] && break
        sleep 0.2
    done
    [[ -n $lines ]] || die "nothing listens on Tracy's port $TRACY_PORT: not a profiling build (--features profile-with-tracy-ondemand)"
    while read -r line; do
        address=$(awk '{print $4}' <<<"$line")
        [[ $line =~ [[:space:]]uid:$uid([[:space:]]|$) ]] ||
            die "a process not $HW_USER's listens on Tracy's port: $address"
        [[ $address == "127.0.0.1:$TRACY_PORT" || $address == "[::1]:$TRACY_PORT" ]] ||
            die "the profiled build listens on every interface ($address): build it with tracy-client/only-localhost"
    done <<<"$lines"
    say "Tracy listens on loopback only: $(awk '{print $4}' <<<"$lines" | tr '\n' ' ')"
}

# Frames are rendered per output and the capture does not tell them apart,
# so a second lit output makes the cadence meaningless.
check_one_output() {
    local outputs
    outputs=$(sed -nE 's/.*Output ([^ ]+): mode [0-9]+x[0-9]+@.*/\1/p' "$1" | sort -u | wc -l)
    ((outputs <= 1)) || die "profile with one monitor: unplug the others before up ($outputs outputs are lit)"
}

hw_profile() {
    local load=${1:?profile: give a LOAD, a name from dev/rig/loads/} seconds=20 bin= compare=
    local capture dir status=0 cstatus=0 cpid lpid hz limit outer
    shift
    while (($#)); do
        case $1 in
            --seconds) seconds=${2:?}; shift 2 ;;
            --bin) bin=${2:?}; shift 2 ;;
            --compare) compare=${2:?}; shift 2 ;;
            *) die "profile: unknown argument $1" ;;
        esac
    done
    [[ $seconds =~ ^[1-9][0-9]*$ ]] || die "profile: --seconds takes a whole number"
    limit=$(setup_limit)
    check_name "$load" profile
    [[ -f $RIG/loads/$load && -x $RIG/loads/$load ]] || die "profile: no load $load in dev/rig/loads/"
    # A load says whether it runs here: one that needs injected input does not.
    load_says "$RIG/loads/$load" rig-hw ||
        die "profile: $load does not run on real hardware (no '# rig-hw: yes' line at its top)"
    [[ -z $compare || -f $compare/summary.json ]] || die "profile: no summary.json in $compare"
    capture=$(tracy_tool capture) || die "no tracy-capture: build it as dev/docs/profiling.md says"
    tracy_tool csvexport >/dev/null || die "no tracy-csvexport: build it as dev/docs/profiling.md says"
    hw_lock
    read_unit
    [[ $UNIT_ACTIVE == inactive || $UNIT_ACTIVE == failed ]] ||
        die "a rig run is up: a profile is a run of its own, rig --hw down first"
    bin=$(resolve_bin "${bin:-$REPO/target/release/driftwm}")
    grep -qaF 127.255.255.255 "$bin" ||
        die "$bin would announce itself to the whole network: build it with --features profile-with-tracy-ondemand,tracy-client/only-localhost"
    [[ -z $(ss -Hltn "sport = :$TRACY_PORT") ]] ||
        die "something already listens on Tracy's port $TRACY_PORT: $(ss -Hltn "sport = :$TRACY_PORT" | awk '{print $4}' | tr '\n' ' ')"
    dir=$(runs_dir)/profile-$(date +%Y%m%d-%H%M%S)-$load-hw
    mkdir -p "$dir"

    hw_up --bin "$bin"
    cpid= lpid=
    # The trap may run after this function's locals are gone.
    trap '[[ -z ${cpid-} ]] || kill "$cpid" 2>/dev/null; [[ -z ${lpid-} ]] || kill -- "-$lpid" 2>/dev/null; hw_down' EXIT
    check_tracy_loopback
    (hw_logs) >"$dir/driftwm.log" || die "reading $HW_LOG failed"
    check_one_output "$dir/driftwm.log"
    # A reaped pid can be handed out again: the trap must not kill it. A
    # failed hw_watch has ended the setup or the load already.
    if load_says "$RIG/loads/$load" rig-setup; then
        run_setup "$RIG/loads/$load" "$dir" "$limit" --hw
        lpid=$SETUP_PID
        hw_watch "$lpid" || { lpid=; abort_run "$WATCH_REASON"; }
        wait "$lpid" || status=$?
        lpid=
        setup_ended "$status" "$load" "$limit" "$dir"
    fi
    # -s counts from the first data; with none, capture waits for ever.
    timeout -k 5 $((seconds + 60)) "$capture" -a 127.0.0.1 -p "$TRACY_PORT" -o "$dir/capture.tracy" \
        -s "$seconds" -f >"$dir/capture.log" 2>&1 &
    cpid=$!
    sleep 1
    say "load $load for $seconds s"
    outer=$(load_limit "$seconds")
    RIG_ARTIFACTS=$dir timeout -k 5 "$outer" "$RIG/loads/$load" "$seconds" --hw \
        >>"$dir/load.log" 2>&1 </dev/null &
    lpid=$!
    hw_watch "$lpid" || { lpid=; abort_run "$WATCH_REASON"; }
    wait "$lpid" || status=$?
    lpid=
    load_ended "$status" "$outer" "$dir"
    wait "$cpid" || cstatus=$?
    cpid=
    ((cstatus == 0)) || die "capture failed: $(tail -3 "$dir/capture.log")"
    # The analysis takes a while, and needs no run.
    trap - EXIT
    hw_down || die "stopping the run failed"
    (hw_logs) >"$dir/driftwm.log" || die "reading $HW_LOG failed"
    check_one_output "$dir/driftwm.log"
    hz=$(sed -nE 's/.*Output [^ ]+: mode [0-9]+x[0-9]+@([0-9.]+)Hz.*/\1/p' "$dir/driftwm.log" | head -n 1)
    [[ -n $hz ]] || { hz=60; say "no output mode line in the log: judging frames against 60 Hz"; }
    TRACY_CSVEXPORT=$(tracy_tool csvexport) timeout 600 python3 "$ANALYZE" \
        "$dir/capture.tracy" --refresh-hz "$hz" --json "$dir/summary.json" | tee "$dir/summary.txt" ||
        die "the analysis failed"
    # load.log holds what the build under test printed too: no control
    # character of it reaches the terminal.
    LC_ALL=C grep -ax 'cost: [ -~]*' "$dir/load.log" | tee -a "$dir/summary.txt" || true
    if [[ -n $compare ]]; then
        python3 "$ANALYZE" --compare "$compare/summary.json" "$dir/summary.json"
    fi
    say "capture and summary: $dir"
}

# The scenarios start terminals from driftrig's PATH, whose first
# directory up empties.
rig_has() {
    local dir
    for dir in /usr/local/bin /usr/bin /bin; do
        [[ -x $dir/$1 ]] && return 0
    done
    return 1
}

helpers_ok() {
    local f
    for f in session-pre session-post session-watch; do
        [[ $(stat -c '%U %a' "$HW_LIBEXEC/$f" 2>/dev/null) == "root 755" ]] || return 1
    done
}

hw_doctor() {
    local missing=0 vt=unknown auto fg active pw listing context
    check() {
        if eval "$2" >/dev/null 2>&1; then
            printf '  ok       %s\n' "$1"
        else
            printf '  MISSING  %s  (%s)\n' "$1" "$3"
            missing=1
        fi
    }
    pw=$(getent passwd "$HW_USER" || true)
    listing=$(sudo -n -l 2>/dev/null || true)
    echo "setup (driftwm-rig-setup install):"
    check "test user $HW_USER" '[[ $(cut -d: -f5 <<<"$pw") == "driftwm rig test sessions" && $(cut -d: -f3 <<<"$pw") -lt 1000 ]]' "driftwm-rig-setup install"
    check "unit $HW_UNIT" '[[ $(stat -c %U /etc/systemd/system/$HW_UNIT) == root ]] && grep -qx "ExecStart=$HW_BIN --backend udev" /etc/systemd/system/$HW_UNIT' "driftwm-rig-setup install"
    check "unit driftwm-rig-watch.service" '[[ $(stat -c %U /etc/systemd/system/driftwm-rig-watch.service) == root ]] && grep -qx "BindsTo=$HW_UNIT" /etc/systemd/system/driftwm-rig-watch.service' "driftwm-rig-setup install"
    check "no drop-ins of $HW_UNIT's own" '[[ $(systemctl show -p DropInPaths --value $HW_UNIT) != *$HW_UNIT.d/* ]]' "remove them: they change what root runs"
    check "helpers root's alone" 'helpers_ok' "driftwm-rig-setup install"
    check "$(dirname "$HW_BIN") owned by $HW_USER" '[[ -d $(dirname $HW_BIN) && ! -L $(dirname $HW_BIN) && $(stat -c %U $(dirname $HW_BIN)) == $HW_USER ]]' "driftwm-rig-setup install"
    if [[ -f /sys/fs/selinux/enforce ]]; then
        context=$(stat -c %C "$(dirname "$HW_BIN")" 2>/dev/null || true)
        check "$(dirname "$HW_BIN") labelled bin_t" '[[ $context == *:bin_t:* ]]' "driftwm-rig-setup install; restorecon"
    fi
    check "$(dirname "$HW_LOG") readable" '[[ -r $(dirname $HW_LOG) && -x $(dirname $HW_LOG) ]]' "sudo /usr/local/sbin/driftwm-rig-setup install --for $(id -un)"
    check "sudo rules for $(id -un)" 'grep -qF "($HW_USER) NOPASSWD: ALL" <<<"$listing" && grep -qF "$SYSTEMCTL start $HW_UNIT" <<<"$listing" && grep -qF "$SYSTEMCTL stop $HW_UNIT" <<<"$listing" && grep -qF "!pam_session" <<<"$listing"' "sudo /usr/local/sbin/driftwm-rig-setup install --for $(id -un)"
    check "$HW_USER does not linger" 'linger_off' "sudo loginctl disable-linger $HW_USER"
    echo "runs:"
    check "grim" '[[ -x /usr/bin/grim ]]' "grim"
    check "alacritty for $HW_USER" 'rig_has alacritty' "alacritty"
    check "foot for $HW_USER" 'rig_has foot' "foot"
    check "kitty for $HW_USER" 'rig_has kitty' "kitty"
    check "jq" 'command -v jq' "jq"
    check "pytest" 'python3 -m pytest --version' "pytest for python3"
    check "ss" 'command -v ss' "ss, from iproute2"
    echo "profiling (optional):"
    check "tracy-capture" 'tracy_tool capture' "build it: dev/docs/profiling.md"
    check "tracy-csvexport" 'tracy_tool csvexport' "build it: dev/docs/profiling.md"
    echo "VTs:"
    if [[ $(systemctl show -p TTYPath --value "$HW_UNIT" 2>/dev/null) =~ ^/dev/tty([0-9]+)$ ]]; then
        vt=${BASH_REMATCH[1]}
    fi
    auto=$(busctl get-property org.freedesktop.login1 /org/freedesktop/login1 \
        org.freedesktop.login1.Manager NAutoVTs 2>/dev/null | cut -d' ' -f2)
    check "the rig's tty$vt above logind's NAutoVTs (${auto:-unknown})" '[[ $vt =~ ^[0-9]+$ && $auto =~ ^[0-9]+$ ]] && ((vt > auto))' "driftwm-rig-setup install --vt N with N above it"
    fg=$(foreground_vt)
    active=$(loginctl show-seat seat0 -p ActiveSession --value 2>/dev/null || true)
    if [[ -n $active ]]; then
        echo "  foreground: tty$fg, session $active of $(loginctl show-session "$active" -p Name --value) (class $(loginctl show-session "$active" -p Class --value), VT $(loginctl show-session "$active" -p VTNr --value))"
    else
        echo "  foreground: tty$fg, no session"
    fi
    read_unit
    echo "  run: $HW_UNIT is $UNIT_ACTIVE"
    return "$missing"
}

hw_refuse() {
    echo "rig --hw: $1" >&2
    exit 2
}

hw_main() {
    local command=${1:-}
    (($#)) && shift
    case $command in
        doctor) hw_doctor "$@" ;;
        up) hw_up "$@" ;;
        status) hw_status "$@" ;;
        restart) hw_restart "$@" ;;
        sh) hw_sh "$@" ;;
        msg) hw_msg "$@" ;;
        logs) hw_logs "$@" ;;
        shot) hw_shot "$@" ;;
        test) hw_test "$@" ;;
        profile) hw_profile "$@" ;;
        down) hw_down "$@" ;;
        input) hw_refuse "no injected input on real hardware: an injected device reaches whichever session is on screen" ;;
        head) hw_refuse "no virtual heads on real hardware: plug a monitor in before up, never during a run" ;;
        relogin) hw_refuse "no relogin on real hardware: the test session is a unit, not a login" ;;
        record) hw_refuse "no recording on real hardware" ;;
        provision) hw_refuse "nothing to provision on real hardware: set it up as dev/docs/rig.md describes" ;;
        "" | -h | --help | help) hw_usage ;;
        *) hw_usage >&2; exit 2 ;;
    esac
}
