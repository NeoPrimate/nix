#!/usr/bin/env bash
source "$HOME/.config/sketchybar/colors.sh"

# Sum of per-process %CPU (a short decaying average) over the core count.
# Much cheaper than `top -l 2`, which burns ~0.5s of CPU per sample.
CPU="$(/bin/ps -A -o %cpu= | awk -v n="$(/usr/sbin/sysctl -n hw.ncpu)" '{s+=$1} END {v=int(s/n); print (v>100?100:v)}')"
[ -z "$CPU" ] && CPU=0

if   [ "$CPU" -gt 80 ]; then COLOR="$RED"
elif [ "$CPU" -gt 50 ]; then COLOR="$PEACH"
elif [ "$CPU" -gt 20 ]; then COLOR="$YELLOW"
else                         COLOR="$GREEN"
fi

sketchybar --set "$NAME" icon="󰻠" icon.color="$COLOR" label="${CPU}%"
