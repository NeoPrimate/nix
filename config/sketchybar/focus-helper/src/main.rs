//! The one program that writes the aerospace workspace pills in SketchyBar.
//!
//! The pills are created once by sketchybarrc: per workspace `<sid>`, a bracket
//! `ws.<sid>` around the letter `space.<sid>` and `MAX_WIN` window slots
//! `win.<sid>.<i>`, then a spacer `gap.<sid>`. This program only `--set`s them.
//!
//! Every mode follows the same pattern, under one file lock:
//!   load state -> update its inputs -> render the whole desired bar ->
//!   send ONLY the properties that differ from what was last sent -> save.
//! Because all writers are serialized and diffed, there is nothing to race
//! (no stale run can repaint an old workspace) and messages stay tiny (a
//! workspace switch is a handful of `--set`s), so the bar never flickers.
//!
//! Modes:
//!   (none)    aerospace exec-on-workspace-change: focused workspace from
//!             $AEROSPACE_FOCUSED_WORKSPACE, no aerospace query -> instant.
//!   refresh   aerospace on-focus-changed, sketchybar timer/wake: focused
//!             window first (moves the chip instantly), then windows per
//!             workspace + app glyphs + left->right order. Overlapping calls
//!             coalesce into one running instance.
//!   refresh --reorder   same, and re-sort the focused workspace by window
//!             position (sent after window moves).
//!   click     a window slot's click_script: focus the window in $NAME's slot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs::{self, OpenOptions, TryLockError};
use std::io::Write;
use std::process::Command;

const STATE: &str = "/tmp/sketchybar_spaces";
const LOCK: &str = "/tmp/sketchybar_spaces.lock";
const REFRESH_LOCK: &str = "/tmp/sketchybar_spaces.refresh";
const DIRTY: &str = "/tmp/sketchybar_spaces.dirty";
/// Window slots per workspace; keep in sync with sketchybarrc.
const MAX_WIN: usize = 8;

/// aerospace's callback PATH doesn't include the nix profile, so tools are
/// absolute. The nix build bakes in exact store paths.
const AEROSPACE: &str = match option_env!("AEROSPACE_BIN") {
    Some(p) => p,
    None => "/etc/profiles/per-user/vb/bin/aerospace",
};

/// Prints "<window-id> <x> <y>" for each CGWindowID argument (aerospace window
/// ids are CGWindowIDs; window bounds need no extra permission).
const POSITIONS_JS: &str = r#"ObjC.import('CoreGraphics');
function run(argv) {
  const want = new Set(argv.map(Number));
  const info = ObjC.castRefToObject($.CGWindowListCopyWindowInfo($.kCGWindowListOptionAll, 0));
  const out = [];
  for (let i = 0; i < info.count; i++) {
    const w = info.objectAtIndex(i);
    const id = w.objectForKey('kCGWindowNumber').js;
    if (!want.has(id)) continue;
    const b = w.objectForKey('kCGWindowBounds');
    out.push(id + ' ' + b.objectForKey('X').js + ' ' + b.objectForKey('Y').js);
  }
  return out.join('\n');
}"#;

// ---------------------------------------------------------------- theme ---

/// The four colors the pills use, from config/sketchybar/colors.sh (resolving
/// one level of `ACCENT=$MAUVE` indirection).
struct Theme {
    accent: String,   // focused background
    base: String,     // focused foreground (on accent)
    surface0: String, // unfocused background
    text: String,     // unfocused foreground
}

impl Theme {
    fn load() -> Theme {
        let mut vars: HashMap<String, String> = HashMap::new();
        let path = format!("{}/.config/sketchybar/colors.sh", env::var("HOME").unwrap_or_default());
        for raw in fs::read_to_string(path).unwrap_or_default().lines() {
            let line = raw.trim();
            let line = line.strip_prefix("export ").unwrap_or(line);
            if let Some((name, val)) = line.split_once('=') {
                let val = val.split('#').next().unwrap_or("").trim().trim_matches('"');
                if !val.is_empty() {
                    vars.insert(name.trim().to_string(), val.to_string());
                }
            }
        }
        let get = |key: &str, default: &str| -> String {
            match vars.get(key) {
                Some(v) => match v.strip_prefix('$') {
                    Some(r) => vars.get(r).cloned().unwrap_or_else(|| default.into()),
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
}

// ---------------------------------------------------------------- state ---

type Props = BTreeMap<String, String>;

/// Everything we know, persisted in STATE (plain text, one record per line).
#[derive(Default)]
struct State {
    all: Vec<String>,                     // ALL <sid...>
    focus: String,                        // FOCUS <sid>
    order: BTreeMap<String, Vec<String>>, // ORDER <sid> <wid...>   (slot order)
    focus_win: HashMap<String, String>,   // FOCUSWIN <sid> <wid>   (last focused per ws)
    glyph: HashMap<String, String>,       // GLYPH <wid> <glyph>
    apps: HashMap<String, String>,        // APP <glyph> <app name>  (icon_map cache)
    sorted_ws: String,                    // SORTED <sid>  ws last sorted by position
    applied: BTreeMap<String, Props>,     // SET <item> <prop>=<value>  (last sent)
}

impl State {
    fn load() -> State {
        let mut s = State::default();
        for line in fs::read_to_string(STATE).unwrap_or_default().lines() {
            let (kind, rest) = line.split_once(' ').unwrap_or((line, ""));
            let mut it = rest.split_whitespace();
            match kind {
                "ALL" => s.all = it.map(str::to_string).collect(),
                "FOCUS" => s.focus = rest.trim().to_string(),
                "SORTED" => s.sorted_ws = rest.trim().to_string(),
                "ORDER" => {
                    if let Some(sid) = it.next() {
                        s.order.insert(sid.into(), it.map(str::to_string).collect());
                    }
                }
                "FOCUSWIN" | "GLYPH" => {
                    if let (Some(k), Some(v)) = (it.next(), it.next()) {
                        let map = if kind == "GLYPH" { &mut s.glyph } else { &mut s.focus_win };
                        map.insert(k.into(), v.into());
                    }
                }
                "APP" => {
                    if let Some((g, name)) = rest.split_once(' ') {
                        s.apps.insert(name.into(), g.into());
                    }
                }
                "SET" => {
                    if let Some((item, kv)) = rest.split_once(' ') {
                        if let Some((k, v)) = kv.split_once('=') {
                            s.applied.entry(item.into()).or_default().insert(k.into(), v.into());
                        }
                    }
                }
                _ => {}
            }
        }
        s
    }

    fn save(&self) {
        let mut out = String::new();
        out += &format!("ALL {}\nFOCUS {}\nSORTED {}\n", self.all.join(" "), self.focus, self.sorted_ws);
        for (sid, wins) in &self.order {
            out += &format!("ORDER {sid} {}\n", wins.join(" "));
        }
        for (sid, wid) in &self.focus_win {
            out += &format!("FOCUSWIN {sid} {wid}\n");
        }
        for (wid, g) in &self.glyph {
            out += &format!("GLYPH {wid} {g}\n");
        }
        for (name, g) in &self.apps {
            out += &format!("APP {g} {name}\n");
        }
        for (item, props) in &self.applied {
            for (k, v) in props {
                out += &format!("SET {item} {k}={v}\n");
            }
        }
        let tmp = format!("{STATE}.{}", std::process::id());
        if fs::write(&tmp, out).is_ok() {
            let _ = fs::rename(&tmp, STATE);
        }
    }

    /// The whole bar as it should look now.
    fn render(&self, t: &Theme) -> BTreeMap<String, Props> {
        let mut bar = BTreeMap::new();
        let mut set = |item: String, kv: &[(&str, String)]| {
            let p: &mut Props = bar.entry(item).or_default();
            for (k, v) in kv {
                p.insert((*k).to_string(), v.clone());
            }
        };
        let off = || "off".to_string();
        let on = || "on".to_string();
        for sid in &self.all {
            let wins = self.order.get(sid).map(Vec::as_slice).unwrap_or(&[]);
            let n = wins.len().min(MAX_WIN);
            let focused = *sid == self.focus;
            if !focused && n == 0 {
                for item in [format!("ws.{sid}"), format!("space.{sid}"), format!("gap.{sid}")] {
                    set(item, &[("drawing", off())]);
                }
                for i in 0..MAX_WIN {
                    set(format!("win.{sid}.{i}"), &[("drawing", off())]);
                }
                continue;
            }
            let (fg, bg) = if focused { (&t.base, &t.accent) } else { (&t.text, &t.surface0) };
            set(format!("ws.{sid}"), &[("drawing", on()), ("background.color", bg.clone())]);
            set(
                format!("space.{sid}"),
                &[
                    ("drawing", on()),
                    ("icon.color", fg.clone()),
                    ("icon.padding_right", if n > 0 { "6" } else { "8" }.into()),
                ],
            );
            set(format!("gap.{sid}"), &[("drawing", on())]);
            let chip_win = if focused && n > 1 { self.focus_win.get(sid) } else { None };
            for i in 0..MAX_WIN {
                let item = format!("win.{sid}.{i}");
                if i >= n {
                    set(item, &[("drawing", off())]);
                    continue;
                }
                let wid = &wins[i];
                let glyph = self.glyph.get(wid).cloned().unwrap_or_else(|| ":default:".into());
                set(
                    item,
                    &[
                        ("drawing", on()),
                        ("label", glyph),
                        ("label.color", fg.clone()),
                        ("background.drawing", if chip_win == Some(wid) { on() } else { off() }),
                        // the last glyph carries the pill's inner right padding
                        ("padding_right", if i + 1 == n { "3" } else { "0" }.into()),
                    ],
                );
            }
        }
        bar
    }

    /// Send the properties that changed since the last paint, in one message.
    fn paint(&mut self) {
        let bar = self.render(&Theme::load());
        let mut msg = String::new();
        for (item, props) in bar {
            let applied = self.applied.entry(item.clone()).or_default();
            let mut head = false;
            for (k, v) in props {
                if applied.get(&k) == Some(&v) {
                    continue;
                }
                if !head {
                    msg += &format!(" --set {item}");
                    head = true;
                }
                msg += &format!(" {k}={v}");
                applied.insert(k, v);
            }
        }
        if !msg.is_empty() {
            let _ = sketchybar_rs::message(msg.trim_start(), None);
        }
    }
}

/// Run `f` on the state and repaint, serialized with every other writer.
fn locked(f: impl FnOnce(&mut State)) {
    let Ok(lock) = OpenOptions::new().create(true).truncate(false).write(true).open(LOCK) else {
        return;
    };
    let _ = lock.lock();
    let mut st = State::load();
    f(&mut st);
    st.paint();
    st.save();
} // lock released on drop

// ------------------------------------------------------------- aerospace ---

fn aerospace(args: &[&str]) -> String {
    Command::new(AEROSPACE)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// (focused workspace, focused window if any).
fn focused() -> (String, Option<String>) {
    let out = aerospace(&["list-windows", "--focused", "--format", "%{workspace}|%{window-id}"]);
    match out.trim().split_once('|') {
        Some((ws, wid)) => (ws.to_string(), Some(wid.to_string())),
        None => (aerospace(&["list-workspaces", "--focused"]).trim().to_string(), None),
    }
}

/// App name -> sketchybar-app-font glyph, via the font's icon_map.sh (one
/// bash call for all names not cached yet).
fn glyphs(names: &[String]) -> HashMap<String, String> {
    let icon_map = option_env!("ICON_MAP").map(str::to_string).or_else(|| {
        env::var("PATH").ok()?.split(':').map(|d| format!("{d}/icon_map.sh")).find(|p| fs::metadata(p).is_ok())
    });
    let Some(icon_map) = icon_map else { return HashMap::new() };
    let out = Command::new("/bin/bash")
        .arg("-c")
        .arg(r#"source "$0"; for a in "$@"; do __icon_map "$a"; printf '%s\n' "$icon_result"; done"#)
        .arg(icon_map)
        .args(names)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    names
        .iter()
        .cloned()
        .zip(out.lines().map(|g| g.split_whitespace().next().unwrap_or(":default:").to_string()))
        .collect()
}

/// Window ids sorted left -> right (then top -> bottom) by on-screen position.
fn by_position(wids: &[String]) -> Option<Vec<String>> {
    let out = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", POSITIONS_JS])
        .args(wids)
        .output()
        .ok()?;
    let mut pos: Vec<(f64, f64, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.to_string(), it.next()?.parse().ok()?, it.next()?.parse().ok()?))
        })
        .map(|(id, x, y)| (x, y, id))
        .collect();
    if pos.len() != wids.len() {
        return None;
    }
    pos.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(pos.into_iter().map(|(_, _, id)| id).collect())
}

// ----------------------------------------------------------------- modes ---

/// Coalescing wrapper: mark dirty; if a refresh is already running it will
/// pick that up, otherwise become the runner and loop until nothing is dirty.
fn refresh(reorder: bool) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(DIRTY) {
        let _ = f.write_all(if reorder { b"r" } else { b"." });
    }
    let Ok(runner) = OpenOptions::new().create(true).truncate(false).write(true).open(REFRESH_LOCK) else {
        return;
    };
    loop {
        match runner.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) | Err(TryLockError::Error(_)) => return,
        }
        let taken = format!("{DIRTY}.taken");
        while fs::rename(DIRTY, &taken).is_ok() {
            let flags = fs::read_to_string(&taken).unwrap_or_default();
            refresh_once(flags.contains('r'));
        }
        let _ = runner.unlock();
        // A trigger that arrived after our last check saw the lock held and left.
        if fs::metadata(DIRTY).is_err() {
            return;
        }
    }
}

fn refresh_once(reorder: bool) {
    // 1. Focus first: cheap query, moves the highlight + chip right away.
    let (fws, fwid) = focused();
    if fws.is_empty() {
        return; // aerospace not answering
    }
    // The focused *workspace* is owned by exec-on-workspace-change, whose events
    // arrive in order; a query answered just before a switch would repaint the
    // workspace we left. Only adopt it at startup and from sketchybar's own
    // timer/wake ($SENDER set), to heal drift.
    let authoritative = env::var("SENDER").is_ok_and(|s| !s.is_empty());
    locked(|st| {
        if authoritative || st.focus.is_empty() {
            st.focus = fws.clone();
        }
        if let Some(w) = &fwid {
            st.focus_win.insert(fws.clone(), w.clone());
        }
    });

    // 2. Windows per workspace (can be slow when aerospace is busy: no lock held).
    let all: Vec<String> = aerospace(&["list-workspaces", "--all"]).split_whitespace().map(str::to_string).collect();
    let mut cur: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut app_of: HashMap<String, String> = HashMap::new();
    for line in aerospace(&["list-windows", "--all", "--format", "%{workspace}|%{window-id}|%{app-name}"]).lines() {
        let mut it = line.splitn(3, '|');
        if let (Some(sid), Some(wid), Some(app)) = (it.next(), it.next(), it.next()) {
            cur.entry(sid.into()).or_default().push(wid.into());
            app_of.insert(wid.into(), app.into());
        }
    }
    if all.is_empty() {
        return;
    }

    let snap = State::load();
    let mut unknown: Vec<String> =
        app_of.values().filter(|a| !snap.apps.contains_key(*a)).cloned().collect::<HashSet<_>>().into_iter().collect();
    unknown.sort();
    let new_apps = if unknown.is_empty() { HashMap::new() } else { glyphs(&unknown) };

    // Sort the focused workspace by position when it may have changed: asked
    // to, its window set changed, or we just arrived on it. Other workspaces'
    // windows are parked off-screen, so they keep their last order.
    let mut sorted: Option<Vec<String>> = None;
    if let Some(wins) = cur.get(&fws).filter(|w| w.len() > 1) {
        let same_set = snap.order.get(&fws).is_some_and(|o| {
            o.iter().collect::<HashSet<_>>() == wins.iter().collect::<HashSet<_>>()
        });
        if reorder || !same_set || snap.sorted_ws != fws {
            sorted = by_position(wins);
            // Switched away meanwhile: positions are of parked windows, useless.
            if focused().0 != fws {
                sorted = None;
            }
        }
    }

    locked(|st| {
        let mut order = BTreeMap::new();
        for (sid, wins) in &cur {
            let o = match &sorted {
                Some(s) if *sid == fws => s.clone(),
                _ => {
                    // previous order for windows still here, then new ones
                    let prev = st.order.get(sid).cloned().unwrap_or_default();
                    let mut o: Vec<String> = prev.into_iter().filter(|w| wins.contains(w)).collect();
                    let fresh: Vec<String> = wins.iter().filter(|w| !o.contains(w)).cloned().collect();
                    o.extend(fresh);
                    o
                }
            };
            order.insert(sid.clone(), o);
        }
        st.all = all;
        st.order = order;
        st.apps.extend(new_apps);
        st.glyph = app_of
            .iter()
            .map(|(wid, app)| (wid.clone(), st.apps.get(app).cloned().unwrap_or_else(|| ":default:".into())))
            .collect();
        let order = &st.order;
        st.focus_win.retain(|sid, wid| order.get(sid).is_some_and(|o| o.contains(wid)));
        if sorted.is_some() {
            st.sorted_ws = fws.clone();
        }
    });
}

/// click_script of `win.<sid>.<i>`: focus the window shown in that slot.
fn click() {
    let name = env::var("NAME").unwrap_or_default();
    let Some((sid, i)) = name.strip_prefix("win.").and_then(|r| r.rsplit_once('.')) else { return };
    let st = State::load();
    let wid = i.parse::<usize>().ok().and_then(|i| st.order.get(sid)?.get(i).cloned());
    if let Some(wid) = wid {
        let _ = Command::new(AEROSPACE).args(["focus", "--window-id", &wid]).status();
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("refresh") => refresh(args.iter().any(|a| a == "--reorder")),
        Some("click") => click(),
        _ => {
            // exec-on-workspace-change
            let focus = env::var("AEROSPACE_FOCUSED_WORKSPACE").unwrap_or_default();
            if !focus.is_empty() {
                locked(|st| st.focus = focus);
            }
        }
    }
}
