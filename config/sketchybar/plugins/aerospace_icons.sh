#!/usr/bin/env bash
# Full recompute of the workspace pills: one `win.<sid>.<window-id>` item per
# window inside each workspace's `ws.<sid>` bracket, a darker chip behind the
# focused window, and pill colors. Runs on window/app/focus changes and on a
# slow timer — NOT on the critical workspace-switch path (the Rust helper
# recolors the pills instantly from the cache written here).
#
# Window order: on the focused workspace, left -> right by on-screen position
# (so the chip tells you whether Hyper+h or Hyper+l is next). Other workspaces'
# windows are parked off-screen by aerospace, so they keep the order they had
# when last focused; new windows are appended.
source "$HOME/.config/sketchybar/colors.sh"
source "$(command -v icon_map.sh)"   # provides __icon_map -> $icon_result
APP_FONT="sketchybar-app-font:Regular:16.0"
# Literal /tmp (not $TMPDIR): the Rust focus helper reads this exact path, and
# macOS gives daemons a per-user $TMPDIR that aerospace's child wouldn't share.
STATE="/tmp/sketchybar_spaces"
POSITIONS_JS="$HOME/.config/sketchybar/plugins/window_positions.js"

key() { printf '%s' "${1//[^a-zA-Z0-9]/_}"; }

FOCUSED="${FOCUSED:-$(aerospace list-workspaces --focused)}"
FOCUSED_WIN="$(aerospace list-windows --focused --format '%{window-id}' 2>/dev/null)"
ALL_WS="$(aerospace list-workspaces --all | tr '\n' ' ')"

# Previous layout from the cache: "ORDER <sid> <wid...>" and "FOCUSWIN <sid> <wid>".
if [ -f "$STATE" ]; then
  while read -r kind sid rest; do
    case "$kind" in
      ORDER)    printf -v "old_$(key "$sid")" '%s' "$rest" ;;
      FOCUSWIN) printf -v "fw_$(key "$sid")" '%s' "$rest" ;;
    esac
  done < "$STATE"
fi

# Current windows: per workspace "wid wid ..." (name order) + glyph per window.
while IFS='|' read -r sid wid app; do
  [ -z "$sid" ] && continue
  __icon_map "$app"
  printf -v "glyph_$wid" '%s' "$icon_result"
  var="cur_$(key "$sid")"
  printf -v "$var" '%s' "${!var}${!var:+ }$wid"
done < <(aerospace list-windows --all --format '%{workspace}|%{window-id}|%{app-name}')

[ -n "$FOCUSED_WIN" ] && printf -v "fw_$(key "$FOCUSED")" '%s' "$FOCUSED_WIN"

# Desired order per workspace.
for sid in $ALL_WS; do
  k="$(key "$sid")"
  cur_var="cur_$k"; old_var="old_$k"
  read -r -a cur <<< "${!cur_var}"
  order=""
  if [ "$sid" = "$FOCUSED" ] && [ "${#cur[@]}" -gt 1 ]; then
    while read -r wid _; do
      order="${order}${order:+ }$wid"
    done < <(/usr/bin/osascript -l JavaScript "$POSITIONS_JS" "${cur[@]}" 2>/dev/null \
               | sort -k2,2n -k3,3n)
    read -r -a check <<< "$order"
    [ "${#check[@]}" -eq "${#cur[@]}" ] || order=""
  fi
  if [ -z "$order" ]; then
    # Keep previous order for windows still here, then append new ones.
    for wid in ${!old_var}; do
      case " ${cur[*]} " in *" $wid "*) order="${order}${order:+ }$wid" ;; esac
    done
    for wid in "${cur[@]}"; do
      case " $order " in *" $wid "*) ;; *) order="${order}${order:+ }$wid" ;; esac
    done
  fi
  printf -v "new_$k" '%s' "$order"
done

# Write the cache first, so the Rust helper sees the new layout ASAP.
nonempty=""
for sid in $ALL_WS; do
  v="new_$(key "$sid")"; [ -n "${!v}" ] && nonempty="$nonempty$sid "
done
{
  printf 'ALL %s\n' "$ALL_WS"
  printf 'NONEMPTY %s\n' "$nonempty"
  for sid in $ALL_WS; do
    k="$(key "$sid")"; v="new_$k"; f="fw_$k"
    [ -n "${!v}" ] && printf 'ORDER %s %s\n' "$sid" "${!v}"
    [ -n "${!f}" ] && printf 'FOCUSWIN %s %s\n' "$sid" "${!f}"
  done
} > "$STATE"

args=()
for sid in $ALL_WS; do
  k="$(key "$sid")"; nv="new_$k"; ov="old_$k"; fv="fw_$k"
  read -r -a wins <<< "${!nv}"

  # Rebuild this workspace's window items only when its window list/order changed.
  if [ "${!nv}" != "${!ov}" ]; then
    rx="/win\\.$(printf '%s' "$sid" | sed 's/[][\.*^$+?(){}|/]/\\&/g')\\..*/"
    sketchybar --remove "$rx" --remove ws."$sid" >/dev/null 2>&1
    prev="space.$sid"
    add=()
    for wid in "${wins[@]}"; do
      g="glyph_$wid"
      add+=(--add item win."$sid"."$wid" left
            --set win."$sid"."$wid"
              icon.drawing=off
              label="${!g}"
              label.font="$APP_FONT"
              label.y_offset=-1
              label.padding_left=5
              label.padding_right=5
              padding_left=0
              padding_right=0
              background.drawing=off
              background.color="$WIN_FOCUS"
              background.corner_radius=5
              background.height=20
              click_script="aerospace focus --window-id $wid"
            --move win."$sid"."$wid" after "$prev")
      prev="win.$sid.$wid"
    done
    members=(space."$sid")
    for wid in "${wins[@]}"; do members+=(win."$sid"."$wid"); done
    sketchybar "${add[@]}" \
      --add bracket ws."$sid" "${members[@]}" \
      --set ws."$sid" background.corner_radius=6 background.height=24
  fi

  # Last item of the pill carries the right-hand inner padding.
  if [ "${#wins[@]}" -gt 0 ]; then
    args+=(--set space."$sid" icon.padding_right=6
           --set win."$sid"."${wins[${#wins[@]}-1]}" padding_right=3)
  else
    args+=(--set space."$sid" icon.padding_right=8)
  fi

  if [ "$sid" = "$FOCUSED" ]; then
    fg="$BASE"; bg="$ACCENT"; draw=on
  elif [ "${#wins[@]}" -gt 0 ]; then
    fg="$TEXT"; bg="$SURFACE0"; draw=on
  else
    draw=off
  fi
  if [ "$draw" = on ]; then
    args+=(--set ws."$sid" drawing=on background.color="$bg"
           --set space."$sid" drawing=on icon.color="$fg"
           --set gap."$sid" drawing=on)
    for wid in "${wins[@]}"; do
      chip=off
      [ "$sid" = "$FOCUSED" ] && [ "${#wins[@]}" -gt 1 ] && [ "$wid" = "${!fv}" ] && chip=on
      args+=(--set win."$sid"."$wid" drawing=on label.color="$fg" background.drawing="$chip")
    done
  else
    args+=(--set ws."$sid" drawing=off --set space."$sid" drawing=off
           --set gap."$sid" drawing=off)
  fi
done
sketchybar "${args[@]}"
