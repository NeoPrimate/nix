//! Fast path for aerospace -> SketchyBar workspace highlighting.
//!
//! Invoked directly by aerospace's `exec-on-workspace-change` (which sets
//! `AEROSPACE_FOCUSED_WORKSPACE` / `AEROSPACE_PREV_WORKSPACE` in the env). Talks
//! to the running SketchyBar over its mach IPC socket — no PATH dependency, no
//! `sketchybar` CLI spawn — so it works from aerospace's minimal environment and
//! is about as fast as a per-switch update can be.
//!
//! It only recolors / toggles drawing. App-icon labels are owned by the bash
//! `aerospace_icons.sh` plugin (which also writes the cache this reads); icons
//! don't change on a mere focus switch, so we never touch `label=`.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::process::Command;

const CACHE: &str = "/tmp/sketchybar_spaces";
/// aerospace's callback PATH doesn't include the nix profile.
const AEROSPACE: &str = "/etc/profiles/per-user/vb/bin/aerospace";

/// The four colors this helper needs, loaded from config/sketchybar/colors.sh —
/// the single source of truth shared with the bash plugins.
struct Theme {
    accent: String,   // focused background
    base: String,     // focused foreground (on accent)
    surface0: String, // unfocused background
    text: String,     // unfocused foreground
}

impl Theme {
    /// Parse colors.sh, resolving one level of `$VAR` indirection (e.g.
    /// `ACCENT=$MAUVE`). Built-in Catppuccin Macchiato values are an inert
    /// fallback used only if the file can't be read (it always exists in a
    /// deployed config, so in practice colors.sh is the only source).
    fn load() -> Theme {
        let mut vars: HashMap<String, String> = HashMap::new();
        if let Ok(home) = env::var("HOME") {
            if let Ok(contents) = fs::read_to_string(format!("{home}/.config/sketchybar/colors.sh")) {
                for raw in contents.lines() {
                    let line = raw.trim();
                    let line = line.strip_prefix("export ").unwrap_or(line);
                    if let Some((name, val)) = line.split_once('=') {
                        // drop inline comments / surrounding quotes / whitespace
                        let val = val.split('#').next().unwrap_or("").trim().trim_matches('"');
                        if !val.is_empty() {
                            vars.insert(name.trim().to_string(), val.to_string());
                        }
                    }
                }
            }
        }
        let get = |key: &str, default: &str| -> String {
            match vars.get(key) {
                Some(v) => match v.strip_prefix('$') {
                    // role points at a palette var (ACCENT=$MAUVE) -> resolve it
                    Some(reference) => vars.get(reference).cloned().unwrap_or_else(|| default.into()),
                    None => v.clone(),
                },
                None => default.into(),
            }
        };
        Theme {
            accent: get("ACCENT", "0xffc6a0f6"),
            base: get("BASE", "0xff24273a"),
            surface0: get("SURFACE0", "0xff363a4f"),
            text: get("TEXT", "0xffcad3f5"),
        }
    }

    /// Pill bracket + letter + window glyphs in the focused colors, plus the
    /// focused-window chip (only meaningful with more than one window).
    fn focused(&self, sid: &str, layout: &Layout) -> String {
        let mut out = format!(
            "--set ws.{sid} drawing=on background.color={} --set space.{sid} drawing=on icon.color={} \
             --set gap.{sid} drawing=on",
            self.accent, self.base
        );
        let wins = layout.order(sid);
        if !wins.is_empty() {
            out += &format!(" --set {} label.color={}", win_regex(sid), self.base);
            if wins.len() > 1 {
                if let Some(wid) = layout.focus_win(sid) {
                    out += &format!(" --set win.{sid}.{wid} background.drawing=on");
                }
            }
        }
        out
    }

    fn unfocused(&self, sid: &str) -> String {
        format!(
            "--set ws.{sid} drawing=on background.color={} --set space.{sid} drawing=on icon.color={} \
             --set gap.{sid} drawing=on --set {} label.color={} background.drawing=off",
            self.surface0, self.text, win_regex(sid), self.text
        )
    }
}

/// SketchyBar regex matching every window item of a workspace.
fn win_regex(sid: &str) -> String {
    let escaped: String = sid
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_string() } else { format!("\\{c}") })
        .collect();
    format!("/win\\.{escaped}\\..*/")
}

fn hidden(sid: &str) -> String {
    format!("--set ws.{sid} drawing=off --set space.{sid} drawing=off --set gap.{sid} drawing=off")
}

/// Cache written by aerospace_icons.sh:
///   ALL <sid...> / NONEMPTY <sid...> / ORDER <sid> <wid...> / FOCUSWIN <sid> <wid>
#[derive(Default)]
struct Layout {
    all: Vec<String>,
    nonempty: Vec<String>,
    order: HashMap<String, Vec<String>>,
    focus_win: HashMap<String, String>,
}

impl Layout {
    fn load() -> Layout {
        let mut l = Layout::default();
        let Ok(contents) = fs::read_to_string(CACHE) else { return l };
        for line in contents.lines() {
            let mut it = line.split_whitespace();
            match it.next() {
                Some("ALL") => l.all = it.map(str::to_string).collect(),
                Some("NONEMPTY") => l.nonempty = it.map(str::to_string).collect(),
                Some("ORDER") => {
                    if let Some(sid) = it.next() {
                        l.order.insert(sid.to_string(), it.map(str::to_string).collect());
                    }
                }
                Some("FOCUSWIN") => {
                    if let (Some(sid), Some(wid)) = (it.next(), it.next()) {
                        l.focus_win.insert(sid.to_string(), wid.to_string());
                    }
                }
                _ => {}
            }
        }
        l
    }

    fn order(&self, sid: &str) -> &[String] {
        self.order.get(sid).map(Vec::as_slice).unwrap_or(&[])
    }

    fn focus_win(&self, sid: &str) -> Option<&str> {
        self.focus_win.get(sid).map(String::as_str)
    }

    fn is_nonempty(&self, sid: &str) -> bool {
        self.nonempty.iter().any(|s| s == sid)
    }
}

/// `focus` mode (aerospace on-focus-changed): move the focused-window chip
/// right away, without waiting for aerospace_icons.sh. Asks aerospace for the
/// focused window, flips the chip within that workspace and records it in the
/// cache, so a later workspace switch restores it on the right window.
fn focus_mode() {
    let Ok(out) = Command::new(AEROSPACE)
        .args(["list-windows", "--focused", "--format", "%{workspace} %{window-id}"])
        .output()
    else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut it = text.split_whitespace();
    let (Some(sid), Some(wid)) = (it.next(), it.next()) else { return };

    let layout = Layout::load();
    let wins = layout.order(sid);
    // Unknown window (new, not yet laid out by the script): leave it to the script.
    if wins.len() > 1 && wins.iter().any(|w| w == wid) {
        let msg = format!(
            "--set {} background.drawing=off --set win.{sid}.{wid} background.drawing=on",
            win_regex(sid)
        );
        let _ = sketchybar_rs::message(&msg, None);
    }

    if layout.focus_win(sid) != Some(wid) {
        if let Ok(contents) = fs::read_to_string(CACHE) {
            let prefix = format!("FOCUSWIN {sid} ");
            let mut lines: Vec<String> = contents
                .lines()
                .filter(|l| !l.starts_with(&prefix))
                .map(str::to_string)
                .collect();
            lines.push(format!("FOCUSWIN {sid} {wid}"));
            let tmp = format!("{CACHE}.{}", std::process::id());
            if fs::write(&tmp, lines.join("\n") + "\n").is_ok() {
                let _ = fs::rename(&tmp, CACHE);
            }
        }
    }
}

fn main() {
    if env::args().nth(1).as_deref() == Some("focus") {
        focus_mode();
        return;
    }
    let focus = env::var("AEROSPACE_FOCUSED_WORKSPACE").unwrap_or_default();
    let prev = env::var("AEROSPACE_PREV_WORKSPACE").unwrap_or_default();
    if focus.is_empty() {
        return;
    }

    let theme = Theme::load();
    let layout = Layout::load();

    let mut parts: Vec<String> = Vec::new();

    if !prev.is_empty() && prev != focus {
        // Minimal update: only the two affected workspaces.
        parts.push(if layout.is_nonempty(&prev) {
            theme.unfocused(&prev)
        } else {
            hidden(&prev) // hide the empty desktop we just left
        });
        parts.push(theme.focused(&focus, &layout)); // always draw focused, even if empty
    } else if !layout.all.is_empty() {
        // Fallback: repaint all (first switch / unknown prev).
        for sid in &layout.all {
            parts.push(if *sid == focus {
                theme.focused(sid, &layout)
            } else if layout.is_nonempty(sid) {
                theme.unfocused(sid)
            } else {
                hidden(sid)
            });
        }
    } else {
        // No cache yet: at least highlight the focused workspace.
        parts.push(theme.focused(&focus, &layout));
    }

    // One batched IPC message (tokens are space-safe: no labels, no spaces).
    // Second arg is the bar name; None uses the default bar.
    let _ = sketchybar_rs::message(&parts.join(" "), None);
}
