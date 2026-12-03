#!/usr/bin/env bash
# Dev session on a Linux desktop: benchd as ROOT (like the systemd service) + the Curve Bench app as the user.
# Until the systemd unit is installed. Needs passwordless sudo. Build first: CARGO_TARGET_DIR=$CB_TARGET cargo build -p benchd, and the app with tauri build --debug --no-bundle.
# The socket lives in the user's runtime dir; benchd makes it 0660 root:root, so it is handed to the user's group.
T=${CB_TARGET:-$HOME/.cache/cb-target}
R=$XDG_RUNTIME_DIR/curve-bench; mkdir -p $R
for p in $(pgrep -x curve-bench-app); do kill "$p"; done
sudo -n pkill -f "^$T/debug/benchd run --console" ; sleep 1
for p in $(pgrep -f "^$T/debug/benchd run --console"); do kill "$p" 2>/dev/null; done
rm -f $R/benchd.sock; sudo -n rm -f $R/benchd.sock
sudo -n setsid nohup $T/debug/benchd run --console --socket $R/benchd.sock > $HOME/.local/share/curve-bench/benchd-console.log 2>&1 < /dev/null &
for i in $(seq 60); do [ -S $R/benchd.sock ] && break; sleep 0.25; done
sudo -n chgrp "$(id -g)" $R/benchd.sock
CB_PIPE=$R/benchd.sock setsid nohup $T/debug/curve-bench-app > $HOME/.local/share/curve-bench/app-console.log 2>&1 < /dev/null &
sleep 3
