# Sourced by the loads beside it; not executable, so rig profile never takes
# it for a load.
#
# A load runs in two phases: `LOAD --setup [--hw]` puts its scene in place
# and returns once the view is at rest, then `LOAD SECONDS [--hw]` runs the
# timed loop over it. Each phase is one `rig sh` running one function inside
# the session, where a `driftwm msg` costs milliseconds instead of an ssh or
# a sudo: a loop on the host could not keep the camera moving, and its
# jitter would read as the compositor's. The functions named s_* are the
# ones that run there. They see no variable of the host's, so every value
# reaches them as an argument.

load_name=$(basename "$0")

load_usage() {
    echo "usage: $load_name --setup [--hw] | $load_name SECONDS [--hw]" >&2
    exit 2
}

seconds= target=() cost_pid= input_pid=
case ${1-} in
    --setup) phase=setup ;;
    *)
        [[ ${1-} =~ ^[1-9][0-9]*$ ]] || load_usage
        phase=timed seconds=$1
        ;;
esac
case ${2-} in
    "") ;;
    --hw) target=(--hw) ;;
    *) load_usage ;;
esac
(($# <= 2)) || load_usage

# The session's own time limit for this phase. A setup ends inside rig's
# limit for it, so it fails with its own message first; never 0, which
# timeout takes for none.
if [[ $phase == setup ]]; then
    [[ ${RIG_SETUP_TIMEOUT:-300} =~ ^[1-9][0-9]*$ ]] ||
        { echo "$load_name: RIG_SETUP_TIMEOUT takes a whole number of seconds" >&2; exit 2; }
    limit=$((${RIG_SETUP_TIMEOUT:-300} - 2))
    ((limit >= 1)) || limit=1
else
    limit=$((seconds + 30))
fi

rig_path=$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/../rig
rig() { "$rig_path" "${target[@]}" "$@"; }

# env_count NAME DEFAULT: the environment variable NAME, a positive whole
# number.
env_count() {
    local value=${!1:-$2}
    [[ $value =~ ^[1-9][0-9]*$ ]] || { echo "$load_name: $1 takes a positive whole number, not $value" >&2; exit 2; }
    echo "$value"
}

# grid COUNT COLUMNS: GRID holds X Y of windows 1 to COUNT, 900 x 700 apart
# and centred on the origin, the first row on top (canvas Y points up).
# Both phases compute it, so the timed one finds window N where the setup
# put it.
grid() {
    local count=$1 cols=$2 rows i
    rows=$(((count + cols - 1) / cols))
    GRID=()
    for ((i = 0; i < count; i++)); do
        GRID+=($((i % cols * 900 - (cols - 1) * 450)) $(((rows - 1) * 350 - i / cols * 700)))
    done
}

# in_session FUNCTION ARGS...: FUNCTION inside the session, under a timeout
# there: the host's timeout ends only the ssh or the sudo, never what runs
# inside. The script travels on stdin, as sudo logs a command line, and is
# read whole before the phase starts, so nothing started inside inherits
# it. The tools this wrapper line starts go by full path: on real hardware
# the build under test owns the first directory of the PATH. A timeout
# inside means a hang: the phase fails with its own message.
in_session() {
    local inner status=0
    inner="set -euo pipefail
shopt -s inherit_errexit
$(declare -f $(compgen -A function s_))
s_begin $limit $(printf %q "$load_name")
$(printf '%q ' "$@")"
    RIG_TIMEOUT=$((limit + 30)) rig sh "exec /usr/bin/timeout -k 2 $limit /usr/bin/bash -c \"\$(/usr/bin/cat)\" $(printf %q "$load_name") </dev/null" <<<"$inner" ||
        status=$?
    if ((status == 124 || status == 137)); then
        echo "$load_name: the $phase phase did not end within $limit s: something hung" >&2
        exit 3
    fi
    return "$status"
}

# in_session_brief FUNCTION ARGS...: in_session for a few reads, bounded
# far inside the phase's limit.
in_session_brief() {
    local limit=20
    in_session "$@"
}

load_fail() {
    echo "$load_name: $*" >&2
    exit 1
}

# The gesture loads' timed phase drives the input tool's long-lived mode
# from here: one set of devices for the whole phase, which take seconds to
# appear, and one op list per line. Every wait has a deadline, so a hang
# fails the load with its own message well inside rig profile's limit;
# nothing started here outlives the load.

# vm_only: injected input reaches whichever session is on screen, so the
# real-hardware target has none.
vm_only() {
    ((${#target[@]} == 0)) && return 0
    echo "$load_name needs injected input, which the real-hardware target does not have" >&2
    exit 2
}

tree() {
    local child
    echo "$1"
    for child in $(pgrep -P "$1"); do tree "$child"; done
}

# Only a pid this load started, never 0: `kill -- -0` signals the load's own
# process group.
input_cleanup() {
    if [[ $cost_pid =~ ^[1-9][0-9]*$ ]]; then
        # shellcheck disable=SC2046
        kill $(tree "$cost_pid") 2>/dev/null || true
    fi
    if [[ $input_pid =~ ^[1-9][0-9]*$ ]]; then kill -- "-$input_pid" 2>/dev/null || true; fi
}

# input_open MAX_SECONDS: the input tool's long-lived mode, MAX_SECONDS for
# each op list, and its mouse and keyboard up. Its timeout leads a process
# group, so the group goes with it. It refuses the real-hardware target
# itself, so a load that forgets vm_only still injects nothing there.
input_open() {
    vm_only
    local run=$(($1 + 60))
    command -v jq >/dev/null || load_fail "jq is not installed on this machine"
    trap input_cleanup EXIT
    # A write to a tool that has gone then fails instead of ending the load
    # before its clean-up.
    trap '' PIPE
    coproc RIG_INPUT {
        export RIG_TIMEOUT=$run
        exec timeout -k 5 $((run + 10)) "$rig_path" input --max-seconds "$1" --serve
    }
    # Bash unsets these, and closes its own copies of the pipes, once it
    # reaps the coprocess: a reply already in the pipe stays readable here.
    input_pid=$RIG_INPUT_PID input_w=${RIG_INPUT[1]}
    exec {input_r}<&"${RIG_INPUT[0]}"
    input_reply 30
}

# input_reply SECONDS: the tool's answer to the last list, its lines in
# INPUT_LINES. A failed list, an exit or no answer within SECONDS fails the
# load.
input_reply() {
    local reply= status=0
    IFS= read -r -t "$1" -u "$input_r" reply 2>/dev/null || status=$?
    if ((status > 128)); then
        load_fail "the input tool did not answer within $1 s"
    elif ((status != 0)); then
        load_fail "the input tool exited"
    fi
    jq -e '.ok == true' >/dev/null 2>&1 <<<"$reply" ||
        load_fail "the input tool failed: $(jq -r '.error, .lines[]' 2>/dev/null <<<"$reply" || echo "$reply")"
    INPUT_LINES=$(jq -r '.lines[]' <<<"$reply")
}

# input_send SECONDS OPS: one op list, answered within SECONDS. The tool
# reads a list per line.
input_send() {
    [[ $2 != *$'\n'* ]] || load_fail "an op list is one line: $2"
    printf '%s\n' "$2" 2>/dev/null >&"$input_w" || load_fail "the input tool is gone"
    input_reply "$1"
}

# input_close: with its input closed the tool lets go of what it holds,
# removes its devices and exits.
input_close() {
    local status=0
    # Braced: a redirection on a bare exec would stay for the rest of the load.
    { exec {input_w}>&-; } 2>/dev/null
    gone "$input_pid" 15 || load_fail "the input tool did not exit within 15 s of its input closing"
    wait "$input_pid" 2>/dev/null || status=$?
    input_pid=
    ((status == 0)) || load_fail "the input tool exited with $status"
}

gone() {
    local end=$((SECONDS + $2))
    while kill -0 "$1" 2>/dev/null; do
        ((SECONDS < end)) || return 1
        sleep 0.1
    done
}

# cost_start SECONDS [FUNCTION ARGS...]: the cost line over the next
# SECONDS, from the session, while this goes on driving input: FUNCTION
# SECONDS ARGS... there, s_cost_sleep by default.
cost_start() {
    in_session "${2:-s_cost_sleep}" "$1" "${@:3}" &
    cost_pid=$!
}

cost_wait() {
    local status=0
    gone "$cost_pid" 20 || load_fail "the cost sample did not end"
    wait "$cost_pid" || status=$?
    cost_pid=
    ((status == 0)) || load_fail "the cost sample failed (exit $status)"
}

# s_begin LIMIT NAME: every wait in the phase ends at S_DEADLINE, a few
# seconds inside the phase's timeout, so it fails with its own message.
s_begin() {
    S_NAME=$2
    S_DEADLINE=$(($(s_now) + ($1 > 6 ? $1 - 5 : 1) * 1000000))
}

s_fail() {
    echo "$S_NAME: $*" >&2
    exit 1
}

s_now() {
    echo "${EPOCHREALTIME//[!0-9]/}"
}

# s_sleep_until T: sleep to the microsecond T, so a loop keeps its period
# whatever its msg calls cost.
s_sleep_until() {
    local left frac
    left=$(($1 - $(s_now)))
    ((left > 0)) || return 0
    printf -v frac %06d $((left % 1000000))
    sleep "$((left / 1000000)).$frac"
}

# s_need PROGRAM...: everything a phase runs beyond bash, coreutils and
# procps, checked before it starts anything.
s_need() {
    local program missing=0
    for program in "$@"; do
        command -v "$program" >/dev/null && continue
        case $program in
            footclient) echo "$S_NAME: footclient is not installed in the session (it comes with foot)" >&2 ;;
            *) echo "$S_NAME: $program is not installed in the session" >&2 ;;
        esac
        missing=1
    done
    ((missing == 0)) || exit 1
}

s_state() {
    driftwm msg --json state
}

s_view_now() {
    s_state | jq -r '.Ok.State | "camera (\(.camera[0]), \(.camera[1])) zoom \(.zoom)"'
}

# A foot server on a socket of the loads' own, so no other server's
# terminals mix in. A socket file whose server died stays behind: only one
# that listens counts. foot takes over a stale file and refuses a live one.
s_foot_server() {
    local socket=$XDG_RUNTIME_DIR/rig-load-foot.sock end
    [[ -n $(ss -Hxl src "$socket") ]] && return 0
    rm -f "$socket"
    setsid -f foot --server="$socket" >/dev/null 2>&1 </dev/null
    end=$(($(s_now) + 15000000))
    until [[ -n $(ss -Hxl src "$socket") ]]; do
        (($(s_now) < end)) || s_fail "the foot server did not listen on $socket within 15 s"
        sleep 0.1
    done
}

# s_windows PREFIX: "N ID X Y W H" per window whose app id is PREFIX and a
# number N. An app id selector matches substrings (rig-load-1 would take
# rig-load-10 too), so a window is only ever addressed by its id.
s_windows() {
    s_state | jq -r --arg p "$1" '.Ok.State.windows[]
        | select((.app_id | startswith($p)) and (.app_id | ltrimstr($p) | test("^[0-9]+$")))
        | "\(.app_id | ltrimstr($p)) \(.id) \(.position[0]) \(.position[1]) \(.size[0]) \(.size[1])"'
}

# s_open PREFIX COUNT [COMMAND...]: terminals PREFIX1 to PREFIX<COUNT> from
# the loads' foot server, on a canvas that has none of them yet (leftovers
# of an earlier setup would be counted as this one's). footclient --no-wait
# leaves no process of its own and fails when the server does not answer.
s_open() {
    local prefix=$1 count=$2 found i out
    shift 2
    found=$(s_windows "$prefix" | wc -l)
    ((found == 0)) || s_fail "found $found windows $prefix* before opening any: restart the compositor first"
    (($# == 0)) || set -- -- "$@"
    for ((i = 1; i <= count; i++)); do
        out=$(footclient --server-socket="$XDG_RUNTIME_DIR/rig-load-foot.sock" --no-wait \
            --app-id "$prefix$i" "$@" 2>&1 </dev/null) || s_fail "footclient failed: $out"
    done
}

# s_place END PREFIX X1 Y1 X2 Y2 ...: move window N of PREFIX to (XN, YN),
# retrying until the move is accepted or the microsecond END. Some builds
# list a window in `state` before `move` takes it, others only once it is
# placed: acceptance is the test that holds on both.
s_place() {
    local end=$1 prefix=$2 start list index id rest placed=0 count found
    shift 2
    local -a xy=("$@") moved=()
    count=$((${#xy[@]} / 2))
    start=$(s_now)
    while :; do
        list=$(s_windows "$prefix")
        while read -r index id rest; do
            [[ -n $index ]] || continue
            index=$((10#$index))
            ((index <= count)) && [[ -z ${moved[index]-} ]] || continue
            if driftwm msg move --id "$id" -- "${xy[2 * index - 2]}" "${xy[2 * index - 1]}" >/dev/null 2>&1; then
                moved[index]=1
                placed=$((placed + 1))
            fi
        done <<<"$list"
        ((placed < count)) || break
        (($(s_now) < end)) ||
            s_fail "only $placed of $count windows $prefix* appeared within $(((end - start) / 1000000)) s"
        sleep 0.15
    done
    found=$(s_windows "$prefix" | wc -l)
    ((found == count)) || s_fail "found $found windows $prefix*, expected $count: restart the compositor first"
}

# s_setup_grid X1 Y1 ...: terminals rig-load-1 to rig-load-N at those
# points, then the camera on the origin at zoom 1, at rest.
s_setup_grid() {
    s_need foot footclient jq ss setsid
    s_foot_server
    s_open rig-load- $(($# / 2))
    s_place "$S_DEADLINE" rig-load- "$@"
    echo "setup: $(($# / 2)) windows placed"
    s_view 0 0 1
}

# s_rest: until camera and zoom read the same for half a second. A flight
# eases out and lands within half a pixel, so equal reads mean it is over.
s_rest() {
    local view last= since now
    while :; do
        view=$(s_state | jq -c '.Ok.State | [.camera, .zoom]')
        now=$(s_now)
        if [[ $view != "$last" ]]; then
            last=$view since=$now
        elif ((now - since >= 500000)); then
            return 0
        fi
        ((now < S_DEADLINE)) || s_fail "the view did not come to rest; last read $view"
        sleep 0.1
    done
}

# s_view X Y ZOOM: the camera, then the zoom, each to rest. `zoom` anchors
# on the viewport's centre, so the camera holds, and answers with the level
# it clamped ZOOM to. A view that rests anywhere else was moved by
# something besides this, and the scene it shows is not the one asked for.
s_view() {
    local zoom view
    driftwm msg camera -- "$1" "$2" >/dev/null
    s_rest
    zoom=$(driftwm msg zoom "$3")
    s_rest
    view=$(s_state | jq -r --argjson x "$1" --argjson y "$2" --argjson z "$zoom" '.Ok.State
        | "camera (\(.camera[0]), \(.camera[1])) zoom \(.zoom)"
          + " \((.camera[0] - $x | . * .) <= 1 and (.camera[1] - $y | . * .) <= 1
                and (.zoom - $z | . * .) <= ($z * 1e-6 | . * .))"')
    [[ $view == *" true" ]] ||
        s_fail "the view rests at ${view% *}, not camera ($1, $2) zoom $zoom: something else moved it"
    echo "camera ($1, $2), zoom $zoom (asked $3), at rest"
}

# s_fit_zoom CX CY W H X1 Y1 ...: the zoom that shows frames of W x H at
# every point, with the camera at (CX, CY), in 90 % of the first output,
# and never above 1.
s_fit_zoom() {
    local size
    size=$(s_state | jq -r '.Ok.State.outputs[0].size | "\(.[0]) \(.[1])"')
    awk -v size="$size" 'BEGIN {
        split(size, o, " ")
        for (i = 5; i < ARGC; i += 2) {
            dx = ARGV[i] - ARGV[1]; dy = ARGV[i + 1] - ARGV[2]
            if (dx < 0) dx = -dx
            if (dy < 0) dy = -dy
            if (dx + ARGV[3] / 2 > hx) hx = dx + ARGV[3] / 2
            if (dy + ARGV[4] / 2 > hy) hy = dy + ARGV[4] / 2
        }
        z = 0.9 * (o[1] / 2 / hx < o[2] / 2 / hy ? o[1] / 2 / hx : o[2] / 2 / hy)
        printf "%.4f\n", z < 1 ? z : 1
    }' "$@"
}

# s_find PREFIX COUNT: IDS[N] is the id of window N of PREFIX, all COUNT of
# them there, or the phase fails: a profile of an empty canvas must not pass
# for a result.
s_find() {
    local prefix=$1 count=$2 list index id rest i
    IDS=()
    list=$(s_windows "$prefix")
    while read -r index id rest; do
        [[ -z $index ]] || IDS[10#$index]=$id
    done <<<"$list"
    ((${#IDS[@]} > 0)) || s_fail "no windows $prefix*: run $S_NAME --setup first"
    for ((i = 1; i <= count; i++)); do
        [[ -n ${IDS[i]-} ]] || s_fail "found ${#IDS[@]} windows $prefix*, not 1 to $count: restart the compositor and run $S_NAME --setup"
    done
    ((${#IDS[@]} == count)) || s_fail "found ${#IDS[@]} windows $prefix*, expected $count: restart the compositor and run $S_NAME --setup"
}

# s_fly SECONDS PERIOD_MS X1 Y1 ...: the camera to each point in turn,
# round and round, a new target every PERIOD_MS, for SECONDS.
s_fly() {
    local period=$(($2 * 1000)) end next i=0 sent=0
    end=$(($(s_now) + $1 * 1000000))
    shift 2
    local -a xy=("$@")
    next=$(s_now)
    while ((next < end)); do
        driftwm msg camera -- "${xy[i]}" "${xy[i + 1]}" >/dev/null
        sent=$((sent + 1))
        i=$(((i + 2) % ${#xy[@]}))
        next=$((next + period))
        s_sleep_until "$next"
    done
    echo "$sent camera targets, one every $((period / 1000)) ms"
}

# The cost line: what the compositor spends while a phase runs, from /proc
# and /sys alone, so measuring sends it nothing. s_cost_begin before the
# work, s_cost_end after it. Wakeups are voluntary context switches; CPU
# time is per thread, both summed over the threads present at both ends
# (a total over task/* goes wrong when a thread exits). A profiler's
# threads are left out: a connected capture keeps them busy. A number
# without a source is left out, and nothing here fails the phase.

# s_cost_threads PID: "TID CPU_NS WAKEUPS NAME" per thread. schedstat
# counts nanoseconds; stat's clock ticks are too coarse for an idle scene.
# A thread can exit between the glob and any read.
s_cost_threads() {
    local dir comm ns wake key value rest
    local -a f
    for dir in /proc/"$1"/task/*; do
        { read -r comm <"$dir/comm"; } 2>/dev/null || continue
        if ! { read -r ns rest <"$dir/schedstat"; } 2>/dev/null; then
            { read -r rest <"$dir/stat"; } 2>/dev/null || continue
            # utime and stime: the 12th and 13th words after the name.
            read -ra f <<<"${rest##*) }"
            ((${#f[@]} > 12)) || continue
            ns=$(((f[11] + f[12]) * 1000000000 / S_COST_HZ))
        fi
        wake=
        while read -r key value rest; do
            if [[ $key == voluntary_ctxt_switches: ]]; then wake=$value; fi
        done 2>/dev/null <"$dir/status" || continue
        [[ $ns =~ ^[0-9]+$ && $wake =~ ^[0-9]+$ ]] || continue
        echo "${dir##*/} $ns $wake $comm"
    done
}

# s_cost_gpu: the busy-share file of the one card that drives a display.
# Reading another GPU's could wake it; with two driving displays, which
# one does the work is unknown.
s_cost_gpu() {
    local connector card status enabled value
    local -A cards=()
    for connector in /sys/class/drm/card*-*; do
        { read -r status <"$connector/status" && read -r enabled <"$connector/enabled"; } 2>/dev/null ||
            continue
        [[ $status == connected && $enabled == enabled ]] || continue
        card=${connector##*/}
        cards[${card%%-*}]=1
    done
    ((${#cards[@]} == 1)) || return 0
    card=/sys/class/drm/${!cards[*]}/device/gpu_busy_percent
    if { read -r value <"$card"; } 2>/dev/null && [[ $value =~ ^[0-9]+$ ]]; then echo "$card"; fi
}

# s_cost_batteries: the machine's own batteries; a wireless mouse's says
# scope Device.
s_cost_batteries() {
    local supply type scope
    for supply in /sys/class/power_supply/*; do
        { read -r type <"$supply/type"; } 2>/dev/null || continue
        [[ $type == Battery ]] || continue
        scope=System
        { read -r scope <"$supply/scope"; } 2>/dev/null || true
        if [[ $scope == System ]]; then echo "$supply"; fi
    done
}

# s_cost_drain BATTERY...: S_DRAIN, the microwatts drawn from those
# discharging, or empty while none is. Some report current and voltage
# instead of power, and a gauge without a reading says 0.
s_cost_drain() {
    local supply status p c v w total=0 any=
    for supply in "$@"; do
        { read -r status <"$supply/status"; } 2>/dev/null || continue
        [[ $status == Discharging ]] || continue
        w=0
        if { read -r p <"$supply/power_now"; } 2>/dev/null && [[ $p =~ ^-?[0-9]+$ ]]; then
            w=$((10#${p#-}))
        fi
        if ((w == 0)) && { read -r c <"$supply/current_now" && read -r v <"$supply/voltage_now"; } 2>/dev/null &&
            [[ $c =~ ^-?[0-9]+$ && $v =~ ^-?[0-9]+$ ]]; then
            w=$((10#${c#-} * 10#${v#-} / 1000000))
        fi
        ((w > 0)) || continue
        total=$((total + w)) any=1
    done
    S_DRAIN=
    if [[ -n $any ]]; then S_DRAIN=$total; fi
}

# s_cost_sample END GPU_FILE BATTERY...: "gpu PERCENT" and "drain
# MICROWATTS" lines every 2 s until the microsecond END; the gauges update
# every few seconds. It runs through the phase it measures, so a tick
# starts no process: the wait is a read on a pipe that never has data.
s_cost_sample() {
    local end=$1 gpu=$2 value tick
    shift 2
    exec {tick}<> <(:)
    while ((${EPOCHREALTIME//[!0-9]/} < end)); do
        if [[ -n $gpu ]] && { read -r value <"$gpu"; } 2>/dev/null && [[ $value =~ ^[0-9]+$ ]]; then
            echo "gpu $value"
        fi
        s_cost_drain "$@"
        if [[ -n $S_DRAIN ]]; then echo "drain $S_DRAIN"; fi
        read -rt 2 -u "$tick" _ || true
    done
}

# s_cost_drop: the sampler stopped and its file gone, on whatever exit.
s_cost_drop() {
    if [[ -n ${S_COST_SAMPLER-} ]]; then
        kill "$S_COST_SAMPLER" 2>/dev/null || true
        wait "$S_COST_SAMPLER" 2>/dev/null || true
    fi
    if [[ -n ${S_COST_FILE-} ]]; then rm -f "$S_COST_FILE"; fi
    S_COST_SAMPLER= S_COST_FILE=
}

# s_fixed N D DIGITS: N / D rounded to DIGITS decimals, in whole numbers.
s_fixed() {
    local scale=$((10 ** $3)) q
    q=$((($1 * scale * 2 + $2) / ($2 * 2)))
    if (($3 > 0)); then printf '%d.%0*d\n' $((q / scale)) "$3" $((q % scale)); else echo "$q"; fi
}

# s_cost_begin: the compositor's threads as they stand, and the sampler
# when the machine has a GPU share or a battery draining. The sampler
# writes to a file of its own, never to this phase's output, which would
# hold the rig's connection open; a phase that fails before s_cost_end
# leaves neither behind. That clean-up is the session's EXIT trap, which
# s_cost_end clears: a phase sets no EXIT trap of its own between the two.
s_cost_begin() {
    local gpu
    local -a batteries
    S_COST_PID= S_COST_SAMPLER= S_COST_FILE=
    S_COST_PID=$(pgrep -o -x -u "$(id -u)" driftwm) || { S_COST_PID=; return 0; }
    S_COST_HZ=$(getconf CLK_TCK 2>/dev/null) || S_COST_HZ=100
    gpu=$(s_cost_gpu) || gpu=
    mapfile -t batteries < <(s_cost_batteries || true)
    s_cost_drain "${batteries[@]}"
    if [[ -n $gpu || -n $S_DRAIN ]]; then
        if S_COST_FILE=$(mktemp "$XDG_RUNTIME_DIR/rig-load-cost.XXXXXX" 2>/dev/null); then
            trap s_cost_drop EXIT
            s_cost_sample "$S_DEADLINE" "$gpu" "${batteries[@]}" >"$S_COST_FILE" 2>&1 </dev/null &
            S_COST_SAMPLER=$!
        else
            S_COST_FILE=
        fi
    fi
    S_COST_T0=$(s_now)
    S_COST_THREADS=$(s_cost_threads "$S_COST_PID" || true)
    return 0
}

# s_cost_end: one line, "cost: ...", for the time since s_cost_begin. A
# number with nothing to count from is left out, never given as 0.
s_cost_end() {
    local pid threads t1 us tid ns wake comm cpu=0 all=0 main=0 counted=0 main_seen= left_out= line
    local samples= kind value readings gpu_sum=0 gpu_n=0 drain_sum=0 drain_n=0
    local -A cpu0=() wake0=() name0=() distinct=()
    if [[ -n ${S_COST_SAMPLER-} ]]; then
        kill "$S_COST_SAMPLER" 2>/dev/null || true
        wait "$S_COST_SAMPLER" 2>/dev/null || true
        S_COST_SAMPLER=
    fi
    if [[ -n ${S_COST_FILE-} ]]; then
        samples=$(<"$S_COST_FILE") 2>/dev/null || samples=
    fi
    s_cost_drop
    trap - EXIT
    pid=$(pgrep -o -x -u "$(id -u)" driftwm) || pid=
    if [[ -z ${S_COST_PID-} || $pid != "$S_COST_PID" ]]; then
        if [[ -z ${S_COST_PID-} ]]; then
            echo "cost: no compositor was running at the start, no numbers"
        else
            echo "cost: the compositor restarted during the phase, no numbers"
        fi
        return 0
    fi
    threads=$(s_cost_threads "$pid" || true)
    t1=$(s_now)
    us=$((t1 - S_COST_T0))
    ((us > 0)) || us=1
    while read -r tid ns wake comm; do
        [[ -n $tid ]] || continue
        cpu0[$tid]=$ns wake0[$tid]=$wake name0[$tid]=$comm
    done <<<"$S_COST_THREADS"
    while read -r tid ns wake comm; do
        [[ -n $tid && -n ${cpu0[$tid]-} ]] || continue
        if [[ ${name0[$tid]} == Tracy* || $comm == Tracy* ]]; then
            left_out=1
            continue
        fi
        cpu=$((cpu + ns - ${cpu0[$tid]}))
        all=$((all + wake - ${wake0[$tid]}))
        counted=$((counted + 1))
        if ((tid == pid)); then main=$((wake - ${wake0[$tid]})) main_seen=1; fi
    done <<<"$threads"
    line="cost: $(s_fixed "$us" 1000000 1) s"
    if ((counted > 0)); then
        line+=", cpu $(s_fixed "$cpu" $((us * 10)) 2) % of a core, wakeups "
        if [[ -n $main_seen ]]; then line+="$(s_fixed $((main * 1000000)) "$us" 1)/s main thread, "; fi
        line+="$(s_fixed $((all * 1000000)) "$us" 1)/s all threads"
    fi
    while read -r kind value; do
        # The sampler can be stopped mid-line.
        [[ $value =~ ^[0-9]+$ ]] || continue
        case $kind in
            gpu) gpu_sum=$((gpu_sum + value)) gpu_n=$((gpu_n + 1)) ;;
            drain) drain_sum=$((drain_sum + value)) drain_n=$((drain_n + 1)) distinct[$value]=1 ;;
        esac
    done <<<"$samples"
    if ((gpu_n > 0)); then line+=", gpu busy $(s_fixed "$gpu_sum" "$gpu_n" 1) %"; fi
    if ((drain_n > 0)); then
        readings=readings
        ((drain_n > 1)) || readings=reading
        line+=", battery $(s_fixed "$drain_sum" $((drain_n * 1000000)) 2) W"
        line+=" (mean of $drain_n $readings, ${#distinct[@]} distinct)"
    fi
    if [[ -n $left_out ]]; then line+=", profiler threads left out"; fi
    echo "$line"
    return 0
}

# s_cost_sleep SECONDS: the cost line over SECONDS in which this sends the
# compositor nothing.
s_cost_sleep() {
    s_cost_begin
    sleep "$1"
    s_cost_end
}

s_count() {
    s_state | jq '.Ok.State.windows | length'
}

s_empty() {
    local found
    found=$(s_count)
    ((found == 0)) || s_fail "found $found windows before opening any: restart the compositor first"
}

# The idle scenes: windows at rest and nothing sent while the phase runs.
# Every window is on screen: one outside the view draws nothing however
# often it commits.

# s_setup_idle CLOCK CX CY X1 Y1 ...: rig-load-1 to rig-load-N at every
# point but the last and, when CLOCK is 1, rig-clock-1 printing the time
# once a second at the last; then the camera on (CX, CY) at the zoom that
# shows a terminal at every point.
s_setup_idle() {
    local clock=$1 cx=$2 cy=$3 size zoom what=windows
    shift 3
    s_need foot footclient jq ss setsid awk
    s_empty
    s_foot_server
    s_open rig-load- $(($# / 2 - 1))
    if ((clock)); then
        s_open rig-clock- 1 sh -c 'while :; do date +%T; sleep 1; done'
        what="windows and a clock"
    fi
    s_place "$S_DEADLINE" rig-load- "${@:1:$# - 2}"
    if ((clock)); then s_place "$S_DEADLINE" rig-clock- "${@: -2}"; fi
    size=$(s_state | jq -r '.Ok.State.windows[] | select(.app_id == "rig-load-1") | "\(.size[0]) \(.size[1])"')
    # shellcheck disable=SC2086
    zoom=$(s_fit_zoom "$cx" "$cy" $size "$@")
    echo "setup: $(($# / 2 - 1)) $what placed; zoom $zoom shows $(($# / 2)) slots of ${size/ /x}"
    s_view "$cx" "$cy" "$zoom"
}

# s_idle SECONDS COUNT [PREFIX N]...: the cost line over SECONDS on a canvas
# of exactly COUNT windows, N of each PREFIX among them. A leftover client
# that draws would dominate the numbers.
s_idle() {
    local seconds=$1 count=$2 found
    shift 2
    s_need jq
    while (($#)); do
        s_find "$1" "$2"
        shift 2
    done
    found=$(s_count)
    ((found == count)) || s_fail "found $found windows, expected $count: restart the compositor and run $S_NAME --setup"
    s_cost_sleep "$seconds"
}

# idle_scene CLOCK: idle-windows, or idle-clock when CLOCK is 1. Both lay
# out the camera-flights grid and one slot below its middle at one zoom,
# the slot the clock's, so the clock is all that differs.
idle_scene() {
    local windows
    windows=$(env_count RIG_LOAD_WINDOWS 12)
    grid "$windows" 4
    GRID+=(0 $((GRID[${#GRID[@]} - 1] - 700)))
    case $phase in
        setup) in_session s_setup_idle "$1" 0 "$(((GRID[1] + GRID[${#GRID[@]} - 1]) / 2))" "${GRID[@]}" ;;
        timed)
            if (($1)); then
                in_session s_idle "$seconds" $((windows + 1)) rig-load- "$windows" rig-clock- 1
            else
                in_session s_idle "$seconds" "$windows" rig-load- "$windows"
            fi
            ;;
    esac
}
