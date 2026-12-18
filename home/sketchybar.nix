{ pkgs, lib, ... }:
let
  # Compiled helper that owns the SketchyBar workspace pills: aerospace runs it
  # on workspace/focus changes, sketchybar on timer/wake/click. Talks to
  # sketchybar over IPC. Source lives in config/sketchybar/focus-helper.
  aerospace-sketchybar-focus = pkgs.rustPlatform.buildRustPackage {
    pname = "aerospace-sketchybar-focus";
    version = "0.1.0";
    # Exclude the local `target/` dir so cargo build artifacts don't enter the
    # store / change the source hash.
    src = lib.cleanSourceWith {
      src = ../config/sketchybar/focus-helper;
      filter = path: _type: builtins.baseNameOf path != "target";
    };
    cargoLock.lockFile = ../config/sketchybar/focus-helper/Cargo.lock;
    # Absolute tool paths baked in: aerospace's callback PATH has no nix dirs.
    # The aerospace CLI comes from the user profile (same one as the shell).
    env.AEROSPACE_BIN = "/etc/profiles/per-user/vb/bin/aerospace";
    env.ICON_MAP = "${pkgs.sketchybar-app-font}/bin/icon_map.sh";
  };
in {
  home.packages = [ aerospace-sketchybar-focus ];
}
